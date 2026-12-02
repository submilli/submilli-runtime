use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::pem::PemObject as _;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::Utf8Bytes;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Message};
use url::Url;

use super::transport::{
    MAX_WS_RESPONSE_SIZE, MatchScalar, TungsteniteWsClient, WsClient, WsError, WsFrame,
    WsFrameKind, WsOutcome, WsProgress, WsRequest, matches_json_object, validate_headers,
    validate_subprotocols, validate_ws_url,
};
use crate::runtime::call_log::{BodyCopy, mask_url};
use crate::runtime::decision::{
    DecisionLog, DecisionLogConfig, DecisionLogOutput, DecisionRecorder,
};
use crate::runtime::durable::EffectId;
use crate::runtime::effects::{EffectCall, EffectHistory, HistoryError, RecordedOutcome};
use crate::runtime::security::{AllowAllCheck, AuditDecision, CheckOutcome, SecurityCheck};
use crate::runtime::{
    AuthProxy, AuthProxyError, HttpRequest, HttpTransportPolicy, NetworkPolicy, RuntimeConfig,
    StoreData, Vfs, dispatch_main_async, install_runtime_async, instantiate_program_async,
};
use crate::{FileId, compile_script};

const CA_PEM: &[u8] = include_bytes!("../../../tests/http_tls_fixtures/ca.pem");
const CERT_PEM: &[u8] = include_bytes!("../../../tests/http_tls_fixtures/localhost.pem");
const KEY_PEM: &[u8] = include_bytes!("../../../tests/http_tls_fixtures/localhost-key.pem");

fn test_tls_client_config() -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    let cert = CertificateDer::from_pem_slice(CA_PEM).unwrap();
    roots.add(cert).unwrap();
    Arc::new(
        ClientConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth(),
    )
}

fn test_tls_acceptor() -> TlsAcceptor {
    let config = ServerConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from_pem_slice(CERT_PEM).unwrap()],
        PrivateKeyDer::from_pem_slice(KEY_PEM).unwrap(),
    )
    .unwrap();
    TlsAcceptor::from(Arc::new(config))
}

type MockWsResponder =
    Box<dyn Fn(&WsRequest, &WsProgress) -> Result<WsOutcome, WsError> + Send + Sync>;

struct MockWsClient {
    seen: Mutex<Vec<WsRequest>>,
    responder: MockWsResponder,
}

impl MockWsClient {
    fn new(
        responder: impl Fn(&WsRequest, &WsProgress) -> Result<WsOutcome, WsError>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            responder: Box::new(responder),
        })
    }

    fn calls(&self) -> Vec<WsRequest> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl WsClient for MockWsClient {
    async fn exchange(&self, req: &WsRequest, progress: &WsProgress) -> Result<WsOutcome, WsError> {
        self.seen.lock().unwrap().push(req.clone());
        (self.responder)(req, progress)
    }
}

struct PolicyOnlyProxy(Arc<HttpTransportPolicy>);

#[async_trait::async_trait]
impl AuthProxy for PolicyOnlyProxy {
    async fn transform(
        &self,
        req: HttpRequest,
        _caller: &str,
    ) -> Result<HttpRequest, AuthProxyError> {
        Ok(req)
    }

    fn transport_policy(&self) -> Option<Arc<HttpTransportPolicy>> {
        Some(Arc::clone(&self.0))
    }
}

struct RecordingSecurityCheck {
    recorder: Arc<DecisionLog>,
    audits: Mutex<Vec<(String, String, String)>>,
}

impl RecordingSecurityCheck {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            recorder: DecisionLog::new(DecisionLogConfig::default(), None),
            audits: Mutex::new(Vec::new()),
        })
    }

    fn log(&self) -> DecisionLogOutput {
        self.recorder.finish()
    }

    fn audits(&self) -> Vec<(String, String, String)> {
        self.audits.lock().unwrap().clone()
    }
}

impl SecurityCheck for RecordingSecurityCheck {
    fn check(
        &self,
        _caller: &str,
        _capability: &str,
        _metadata: &serde_json::Value,
    ) -> CheckOutcome {
        CheckOutcome::Allow { rule: None }
    }

    fn recorder(&self) -> Option<&dyn DecisionRecorder> {
        Some(&*self.recorder)
    }

    fn audit(&self, decision: AuditDecision<'_>) {
        self.audits.lock().unwrap().push((
            decision.capability.to_string(),
            decision.source.to_string(),
            decision.reason.unwrap_or_default().to_string(),
        ));
    }
}

type RecordedEntry = (String, [u8; 32], Option<RecordedOutcome>);

#[derive(Default)]
struct InMemoryHistory {
    entries: Mutex<Vec<RecordedEntry>>,
    cursor: Mutex<usize>,
}

impl InMemoryHistory {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn reset_for_replay(&self) {
        *self.cursor.lock().unwrap() = 0;
    }

    fn snapshot(&self) -> Vec<(String, [u8; 32], Option<RecordedOutcome>)> {
        self.entries.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl EffectHistory for InMemoryHistory {
    async fn begin(
        &self,
        operation: &str,
        fingerprint: [u8; 32],
    ) -> Result<EffectCall, HistoryError> {
        let mut cursor = self.cursor.lock().unwrap();
        let mut entries = self.entries.lock().unwrap();
        let idx = *cursor;
        *cursor += 1;
        if let Some((op, fp, recorded)) = entries.get(idx) {
            if op != operation || *fp != fingerprint {
                return Err(HistoryError(format!(
                    "replay mismatch at {idx}: expected {op}, got {operation}"
                )));
            }
            return Ok(EffectCall {
                id: EffectId::stub().unwrap(),
                sequence: idx as u64,
                recorded: recorded.clone(),
            });
        }
        entries.push((operation.to_string(), fingerprint, None));
        Ok(EffectCall {
            id: EffectId::stub().unwrap(),
            sequence: idx as u64,
            recorded: None,
        })
    }

    async fn complete(
        &self,
        call: &EffectCall,
        outcome: RecordedOutcome,
    ) -> Result<(), HistoryError> {
        let mut entries = self.entries.lock().unwrap();
        entries[call.sequence as usize].2 = Some(outcome);
        Ok(())
    }

    async fn ensure_history_consumed(&self) -> Result<(), HistoryError> {
        Ok(())
    }
}

async fn run_script(
    source: &str,
    configure: impl FnOnce(&mut StoreData),
) -> Result<String, String> {
    let compiled = compile_script(source, "ws_test.ts", FileId(0), &[], &[])
        .map_err(|err| format!("compile failed: {err:?}"))?;
    let cfg = RuntimeConfig::default();
    let engine = cfg.engine().expect("engine");
    let mut data = StoreData::with_vfs("ws-test".into(), Vfs::tempdir().expect("tempdir"));
    data.security_check = Arc::new(AllowAllCheck);
    configure(&mut data);
    let mut store = cfg.store_async(&engine, data).expect("store");
    let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
    let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
    install_runtime_async(&mut linker, &mut store)
        .await
        .expect("install");
    let instance = instantiate_program_async(&linker, &mut store, &module)
        .await
        .expect("instantiate");
    match dispatch_main_async(&mut store, &instance).await {
        Ok(res) => Ok(res.unwrap_or_default()),
        Err(err) => Err(format!("{err:#}")),
    }
}

#[test]
fn url_validation_rejects_malformed_and_whatwg_bypasses() {
    for bad in [
        "",
        "http://example.com/",
        "https://example.com/",
        "file:///etc/passwd",
        "wss:example.com/",
        "wss:/example.com/",
        "wss:@example.com/",
        "wss:\\@example.com/",
        "wss://@example.com/",
        "wss://user:pass@example.com/",
        "wss://example.com:0/",
        "wss://example.com/a/../b",
        "wss://example.com/a/%2E%2E/b",
        "wss://example.com/path#frag",
        "wss://./path",
        "wss://../path",
        "wss://example.com../path",
        "wss://exa mple.com/",
        "wss://example.com\t/a",
        "wss://example.com\\a",
        "ws://example.com/a\nb",
    ] {
        let err = validate_ws_url(bad).unwrap_err();
        assert!(matches!(err, WsError::TypeError(_)), "{bad:?} -> {err:?}");
        assert!(!err.to_string().contains("pass"), "{bad:?} -> {err}");
    }
    let ok = validate_ws_url("wss://EXAMPLE.com./?apiKey=secret&sessionId=s1").unwrap();
    assert_eq!(ok.scheme(), "wss");
    assert_eq!(
        crate::stdlib::url::host_without_trailing_dots(&ok),
        "example.com"
    );
    assert!(validate_ws_url("wss://[::1]:8443/cdp").is_ok());
}

#[test]
fn header_and_subprotocol_validation_enforces_rfc_and_duplicates() {
    assert!(validate_headers(&[("X-Custom".into(), "ok".into())]).is_ok());
    for reserved in [
        "Host",
        "Upgrade",
        "Connection",
        "Sec-WebSocket-Key",
        "Sec-WebSocket-Version",
        "Sec-WebSocket-Accept",
        "Sec-WebSocket-Extensions",
        "Sec-WebSocket-Protocol",
        "Sec-WebSocket-Draft",
        "sec-websocket-custom",
        "Content-Length",
        "Transfer-Encoding",
        "TE",
        "Trailer",
        "Keep-Alive",
        "Proxy-Connection",
    ] {
        assert!(
            matches!(
                validate_headers(&[(reserved.into(), "v".into())]),
                Err(WsError::TypeError(_))
            ),
            "{reserved}"
        );
    }
    assert!(matches!(
        validate_headers(&[("X-Dup".into(), "1".into()), ("x-dup".into(), "2".into())]),
        Err(WsError::TypeError(_))
    ));
    assert!(matches!(
        validate_headers(&[("X-Bad".into(), "a\r\nb".into())]),
        Err(WsError::TypeError(_))
    ));
    assert!(validate_subprotocols(&["jsonrpc.v2".into(), "cdp".into()]).is_ok());
    assert!(matches!(
        validate_subprotocols(&["a".into(), "a".into()]),
        Err(WsError::TypeError(_))
    ));
    assert!(matches!(
        validate_subprotocols(&["bad proto".into()]),
        Err(WsError::TypeError(_))
    ));
    assert!(matches!(
        validate_subprotocols(&["".into()]),
        Err(WsError::RangeError(_))
    ));
}

#[test]
fn match_json_numeric_equality_handles_int_float_zero_and_large_ints() {
    let mut matcher = BTreeMap::new();
    matcher.insert("id".into(), MatchScalar::Number(1.0));
    matcher.insert("zero".into(), MatchScalar::Number(0.0));
    matcher.insert("ok".into(), MatchScalar::Bool(true));
    matcher.insert("tag".into(), MatchScalar::String("cdp".into()));
    matcher.insert("err".into(), MatchScalar::Null);

    let msg: serde_json::Value = serde_json::json!({"id": 1, "zero": -0.0, "ok": true, "tag": "cdp", "err": null, "extra": 99});
    assert!(matches_json_object(&matcher, &msg));

    let msg_float: serde_json::Value =
        serde_json::json!({"id": 1.0, "zero": 0, "ok": true, "tag": "cdp", "err": null});
    assert!(matches_json_object(&matcher, &msg_float));

    // Exact integer above 2^53: 9007199254740993 != 9007199254740992.0
    let mut big = BTreeMap::new();
    big.insert("id".into(), MatchScalar::Number(9_007_199_254_740_992.0));
    let exact: serde_json::Value = serde_json::from_str(r#"{"id":9007199254740992}"#).unwrap();
    let off_by_one: serde_json::Value = serde_json::from_str(r#"{"id":9007199254740993}"#).unwrap();
    assert!(matches_json_object(&big, &exact));
    assert!(!matches_json_object(&big, &off_by_one));
}

#[test]
fn transport_policy_ws_checks_trailing_dots_and_auth_proxy_hosts() {
    let strict = HttpTransportPolicy {
        allow_insecure_http: false,
        auth_proxy_hosts: vec![("api.example.com".into(), true)],
        same_origin_redirects: false,
    };
    assert!(
        strict
            .check_ws_destination(&Url::parse("wss://api.example.com/").unwrap())
            .is_ok()
    );
    let err = strict
        .check_ws_destination(&Url::parse("ws://other.example/").unwrap())
        .unwrap_err();
    assert!(err.to_string().contains("WSS required"));

    let insecure = HttpTransportPolicy {
        allow_insecure_http: true,
        auth_proxy_hosts: vec![("api.example.com".into(), true)],
        same_origin_redirects: false,
    };
    assert!(
        insecure
            .check_ws_destination(&Url::parse("ws://other.example/").unwrap())
            .is_ok()
    );
    // Trailing dot and case difference must still match auth_proxy_hosts!
    for url in [
        "ws://api.example.com/",
        "ws://API.EXAMPLE.COM./",
        "ws://api.example.com./cdp",
    ] {
        let err = insecure
            .check_ws_destination(&Url::parse(url).unwrap())
            .unwrap_err();
        assert!(
            err.to_string().contains("auth_proxy rule"),
            "{url} -> {err}"
        );
    }
    // HTTP trailing-dot fix too
    let http_strict_rule = HttpTransportPolicy {
        allow_insecure_http: true,
        auth_proxy_hosts: vec![("api.example.com".into(), false)],
        same_origin_redirects: false,
    };
    assert!(
        http_strict_rule
            .check_destination(&Url::parse("http://API.example.com./v1").unwrap())
            .is_err()
    );
}

#[test]
fn call_log_masks_encoded_sensitive_query_without_equals() {
    let masked = mask_url("wss://connect.browserbase.com/?apiKey%3Dbb_live_secret&sessionId=s1");
    assert!(!masked.contains("bb_live_secret"), "{masked}");
    assert!(masked.contains("sessionId=s1"), "{masked}");
}

#[tokio::test]
async fn guest_abi_supports_single_message_array_and_optional_fields() {
    let mock = MockWsClient::new(|req, progress| {
        progress.record_inbound(12);
        if req.url.ends_with("/bin") {
            Ok(WsOutcome {
                kind: WsFrameKind::Binary,
                payload: vec![1, 2, 3],
                subprotocol: Some("cdp".into()),
                skipped_frames: 2,
            })
        } else {
            Ok(WsOutcome {
                kind: WsFrameKind::Text,
                payload: br#"{"id":1,"ok":true}"#.to_vec(),
                subprotocol: None,
                skipped_frames: 0,
            })
        }
    });
    let source = r#"
        import { exchange, type Message } from "submilli:ws";
        function main(): string {
            const r1 = exchange("wss://connect.example.com/txt", '{"id":1}', { matchJson: { id: 1 } });
            if (r1.kind !== "text") throw new Error("expected text");
            if (r1.text === undefined) throw new Error("missing text");
            if ("bytes" in r1) throw new Error("bytes should be omitted");
            if ("subprotocol" in r1) throw new Error("subprotocol should be omitted");

            const msgs: Message[] = ["hello", new Uint8Array([9, 8])];
            const r2 = exchange("wss://connect.example.com/bin", msgs, { subprotocols: ["cdp"] });
            if (r2.kind !== "binary") throw new Error("expected binary");
            if (r2.bytes === undefined || r2.bytes.length !== 3) throw new Error("missing bytes");
            if ("text" in r2) throw new Error("text should be omitted");
            if (r2.subprotocol !== "cdp" || r2.skippedFrames !== 2) throw new Error("bad meta");

            const r3 = exchange("wss://connect.example.com/empty", []);
            return r1.text + "|" + r2.subprotocol + "|" + r3.kind;
        }
    "#;
    let out = run_script(source, |data| {
        data.ws_client = Some(mock.clone());
    })
    .await
    .unwrap();
    assert_eq!(out, r#"{"id":1,"ok":true}|cdp|text"#);
    let calls = mock.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].messages, vec![WsFrame::Text(r#"{"id":1}"#.into())]);
    assert_eq!(
        calls[1].messages,
        vec![WsFrame::Text("hello".into()), WsFrame::Binary(vec![9, 8])]
    );
    assert!(calls[2].messages.is_empty());
}

#[tokio::test]
async fn match_json_handles_grown_objects_and_rejects_invalid_shapes() {
    let mock = MockWsClient::new(|req, _| {
        let keys: Vec<String> = req.match_json.as_ref().unwrap().keys().cloned().collect();
        Ok(WsOutcome {
            kind: WsFrameKind::Text,
            payload: serde_json::to_vec(&keys).unwrap(),
            subprotocol: None,
            skipped_frames: 0,
        })
    });
    // Dynamically grow an object past initial inline capacity so spare slots exist;
    // bounded_plain_scalar_entries must not emit phantom null keys.
    let source = r#"
        import { exchange, type MatchValue } from "submilli:ws";
        function main(): string {
            const m: Record<string, MatchValue> = {};
            m["a"] = 1;
            m["b"] = "x";
            m["c"] = true;
            m["d"] = null;
            m["e"] = -0;
            const r = exchange("wss://connect.example.com/", "hi", { matchJson: m });
            return r.text ?? "";
        }
    "#;
    let out = run_script(source, |data| {
        data.ws_client = Some(mock.clone());
    })
    .await
    .unwrap();
    assert_eq!(out, r#"["a","b","c","d","e"]"#);
    let calls = mock.calls();
    assert_eq!(
        calls[0].match_json.as_ref().unwrap().get("e"),
        Some(&MatchScalar::Number(0.0))
    );

    // Reject empty matchJson, NaN, and class instance.
    let bad_source = r#"
        import { exchange } from "submilli:ws";
        class Box { id: number = 1; }
        function catchKind(fn: () => void): string {
            try { fn(); return "ok"; } catch (e) { return e.name; }
        }
        function main(): string {
            const a = catchKind(() => { exchange("wss://connect.example.com/", "x", { matchJson: {} }); });
            const b = catchKind(() => { exchange("wss://connect.example.com/", "x", { matchJson: { id: NaN } }); });
            const c = catchKind(() => { exchange("wss://connect.example.com/", "x", { matchJson: new Box() as unknown as Record<string, number> }); });
            return a + "," + b + "," + c;
        }
    "#;
    let bad = run_script(bad_source, |data| {
        data.ws_client = Some(mock.clone());
    })
    .await
    .unwrap();
    assert_eq!(bad, "RangeError,TypeError,TypeError");
}

#[tokio::test]
async fn map_headers_with_tombstones_stay_bounded_and_redact_secrets_in_call_log() {
    let mock = MockWsClient::new(|_, _| Err(WsError::HandshakeStatus(401)));
    let security = RecordingSecurityCheck::new();
    let source = r#"
        import { exchange } from "submilli:ws";
        function main(): string {
            const h = new Map<string, string>();
            for (let i = 0; i < 40; i++) {
                h.set("X-Tmp-" + i.toString(), "v");
                h.delete("X-Tmp-" + i.toString());
            }
            h.set("X-BB-API-Key", "bb_live_header_secret_999");
            try {
                exchange(
                    "wss://connect.browserbase.com/?apiKey=bb_live_query_secret_888&sessionId=s1",
                    "hello",
                    { headers: h, subprotocols: ["bearer.secret_proto_777"] },
                );
                return "unexpected";
            } catch (e) {
                return e.name + ":" + e.message;
            }
        }
    "#;
    let out = run_script(source, |data| {
        data.ws_client = Some(mock.clone());
        data.security_check = security.clone();
    })
    .await
    .unwrap();
    assert!(out.contains("HTTP 401"), "{out}");
    assert!(!out.contains("bb_live_query_secret_888"), "{out}");
    assert!(!out.contains("bb_live_header_secret_999"), "{out}");
    assert!(!out.contains("secret_proto_777"), "{out}");

    let log_json = format!("{:?}", security.log());
    assert!(!log_json.contains("bb_live_query_secret_888"), "{log_json}");
    assert!(
        !log_json.contains("bb_live_header_secret_999"),
        "{log_json}"
    );
    assert!(!log_json.contains("secret_proto_777"), "{log_json}");
}

#[tokio::test]
async fn durable_replay_returns_recorded_outcome_and_error_without_calling_transport() {
    let history = InMemoryHistory::new();
    let live_mock = MockWsClient::new(|req, progress| {
        progress.record_inbound(14);
        if req.url.ends_with("/timeout") {
            Err(WsError::Timeout)
        } else {
            Ok(WsOutcome {
                kind: WsFrameKind::Text,
                payload: br#"{"targetId":"T1"}"#.to_vec(),
                subprotocol: None,
                skipped_frames: 1,
            })
        }
    });
    let source = r#"
        import { exchange } from "submilli:ws";
        function main(): string {
            const ok = exchange("wss://connect.browserbase.com/?apiKey=secret_replay_key", '{"id":1}', { matchJson: { id: 1 } });
            let errName = "none";
            try {
                exchange("wss://connect.browserbase.com/timeout", "x", { timeoutMs: 500 });
            } catch (e) {
                errName = e.name;
            }
            return (ok.text ?? "") + "|" + errName;
        }
    "#;
    let first = run_script(source, |data| {
        data.ws_client = Some(live_mock.clone());
        data.effects = Some(history.clone());
    })
    .await
    .unwrap();
    assert_eq!(first, r#"{"targetId":"T1"}|TimeoutError"#);
    assert_eq!(live_mock.calls().len(), 2);

    // Ensure recorded outcome bytes never embed the secret query param.
    for (op, _, outcome) in history.snapshot() {
        assert_eq!(op, "ws.exchange");
        if let Some(Ok(bytes)) = outcome {
            let text = String::from_utf8_lossy(&bytes.0);
            assert!(!text.contains("secret_replay_key"), "{text}");
        }
    }

    // Replay with a panicking transport proves replay consumes history deterministically.
    history.reset_for_replay();
    let panicking = MockWsClient::new(|_, _| panic!("replay must not touch the network"));
    let second = run_script(source, |data| {
        data.ws_client = Some(panicking);
        data.effects = Some(history.clone());
    })
    .await
    .unwrap();
    assert_eq!(second, first);
}

#[cfg_attr(skip_http_tests, ignore = "HTTP tests disabled")]
#[tokio::test]
async fn tls_wss_unsolicited_frames_and_single_pong() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = test_tls_acceptor();
    let pong_count = Arc::new(Mutex::new(0_u32));
    let pong_counter = Arc::clone(&pong_count);

    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let tls = acceptor.accept(tcp).await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tls).await.unwrap();
        let incoming = ws.next().await.unwrap().unwrap();
        assert_eq!(
            incoming,
            Message::Text(Utf8Bytes::from(
                r#"{"id":1,"method":"Target.createTarget"}"#
            ))
        );

        // Send a Ping + 5 unsolicited CDP events before the matching reply.
        ws.send(Message::Ping(vec![1, 2, 3].into())).await.unwrap();
        for i in 0..5 {
            ws.send(Message::Text(Utf8Bytes::from(format!(
                r#"{{"method":"Target.targetCreated","seq":{i}}}"#
            ))))
            .await
            .unwrap();
        }
        ws.send(Message::Text(Utf8Bytes::from(
            r#"{"id":1,"result":{"targetId":"ABC123"}}"#,
        )))
        .await
        .unwrap();

        // Drain client frames until close and count Pongs (must be exactly 1, no duplicate Pong).
        while let Some(Ok(frame)) = ws.next().await {
            match frame {
                Message::Pong(p) => {
                    assert_eq!(p.as_ref(), &[1, 2, 3]);
                    *pong_counter.lock().unwrap() += 1;
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    let client = Arc::new(
        TungsteniteWsClient::new(Arc::new(NetworkPolicy::allow_all()))
            .with_tls_config(test_tls_client_config()),
    );
    let source = format!(
        r#"
        import {{ exchange }} from "submilli:ws";
        function main(): string {{
            const r = exchange(
                "wss://localhost:{port}/?apiKey=secret_tls_key",
                '{{"id":1,"method":"Target.createTarget"}}',
                {{ matchJson: {{ id: 1 }}, timeoutMs: 5000 }},
            );
            return (r.text ?? "") + "|" + r.skippedFrames.toString();
        }}
        "#
    );
    let out = run_script(&source, |data| {
        data.ws_client = Some(client);
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out, r#"{"id":1,"result":{"targetId":"ABC123"}}|5"#);
    assert_eq!(
        *pong_count.lock().unwrap(),
        1,
        "must not emit duplicate Pong"
    );
}

#[cfg_attr(skip_http_tests, ignore = "HTTP tests disabled")]
#[tokio::test]
async fn localhost_ws_enforces_limits_redirects_timeout_and_rfc6455_headers() {
    // 1. Default policy rejects ws://; AllowInsecure policy allows it.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        // Case A: 302 redirect (must be refused, never followed)
        let (mut s1, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let _ = s1.read(&mut buf).await;
        s1.write_all(
            b"HTTP/1.1 302 Found\r\nLocation: ws://evil.example/\r\nContent-Length: 0\r\n\r\n",
        )
        .await
        .unwrap();

        // Case B: Unsolicited Sec-WebSocket-Extensions on 101 (must be rejected)
        let (tcp, _) = listener.accept().await.unwrap();
        #[allow(clippy::result_large_err)]
        let add_ext = |_req: &tungstenite::handshake::server::Request,
                       mut resp: tungstenite::handshake::server::Response| {
            resp.headers_mut().insert(
                "sec-websocket-extensions",
                "permessage-deflate".parse().unwrap(),
            );
            Ok(resp)
        };
        let _ = tokio_tungstenite::accept_hdr_async(tcp, add_ext).await;

        // Case C: Cumulative maxBytes overflow across skipped + matched frames
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let _ = ws.next().await;
        ws.send(Message::Text(Utf8Bytes::from(r#"{"ev":"aaaaaaaaaa"}"#)))
            .await
            .unwrap();
        ws.send(Message::Text(Utf8Bytes::from(
            r#"{"id":1,"d":"bbbbbbbbbb"}"#,
        )))
        .await
        .unwrap();

        // Case D: Peer closes before match with secret-looking reason (reason must not echo)
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let _ = ws.next().await;
        ws.send(Message::Close(Some(CloseFrame {
            code: CloseCode::Policy,
            reason: Utf8Bytes::from("internal_peer_secret_reason"),
        })))
        .await
        .unwrap();

        // Case E: Timeout (peer stays silent)
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let _ = ws.next().await;
        tokio::time::sleep(Duration::from_millis(600)).await;
    });

    let client = Arc::new(
        TungsteniteWsClient::new(Arc::new(NetworkPolicy::allow_all())).allow_insecure_ws(),
    );
    let progress = WsProgress::default();

    // Default client (without allow_insecure_ws) refuses ws://
    let strict_client = TungsteniteWsClient::new(Arc::new(NetworkPolicy::allow_all()));
    let req_base = WsRequest {
        url: format!("ws://{addr}/rpc?apiKey=secret_param"),
        headers: vec![],
        subprotocols: vec![],
        messages: vec![WsFrame::Text("hi".into())],
        match_json: None,
        timeout_ms: 2_000,
        max_bytes: 1024,
        max_frames: 16,
        transport_policy: None,
    };
    assert!(matches!(
        strict_client.exchange(&req_base, &progress).await,
        Err(WsError::Policy(_))
    ));

    // Case A: 302 rejected as HandshakeStatus(302), no Location or query echoed
    let err_a = client.exchange(&req_base, &progress).await.unwrap_err();
    assert!(matches!(err_a, WsError::HandshakeStatus(302)), "{err_a:?}");
    assert!(!err_a.to_string().contains("evil.example"), "{err_a}");
    assert!(!err_a.to_string().contains("secret_param"), "{err_a}");

    // Case B: Unsolicited Sec-WebSocket-Extensions rejected
    let err_b = client.exchange(&req_base, &progress).await.unwrap_err();
    assert!(matches!(err_b, WsError::Protocol(_)), "{err_b:?}");

    // Case C: Cumulative maxBytes overflow -> TooLarge (RangeError)
    let mut req_c = req_base.clone();
    req_c.max_bytes = 24;
    req_c.match_json = Some(BTreeMap::from([("id".into(), MatchScalar::Number(1.0))]));
    let err_c = client.exchange(&req_c, &progress).await.unwrap_err();
    assert!(
        matches!(err_c, WsError::TooLarge { limit: 24 }),
        "{err_c:?}"
    );

    // Case D: Close before match, peer reason scrubbed
    let err_d = client.exchange(&req_base, &progress).await.unwrap_err();
    assert!(
        matches!(err_d, WsError::ClosedBeforeReply { code: Some(1008) }),
        "{err_d:?}"
    );
    assert!(
        !err_d.to_string().contains("internal_peer_secret_reason"),
        "{err_d}"
    );

    // Case E: Timeout -> WsError::Timeout
    let mut req_e = req_base.clone();
    req_e.timeout_ms = 200;
    let err_e = client.exchange(&req_e, &progress).await.unwrap_err();
    assert!(matches!(err_e, WsError::Timeout), "{err_e:?}");

    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn ssrf_deny_private_blocks_loopback_and_emits_egress_guard_audit() {
    let security = RecordingSecurityCheck::new();
    let policy = Arc::new(NetworkPolicy::deny_private());
    let ws_policy = Arc::new(HttpTransportPolicy {
        allow_insecure_http: false,
        auth_proxy_hosts: vec![],
        same_origin_redirects: false,
    });
    let source = r#"
        import { exchange } from "submilli:ws";
        function main(): string {
            try {
                exchange("wss://127.0.0.1:443/cdp?apiKey=secret_ssrf", "hi");
                return "unexpected";
            } catch (e) {
                return e.message;
            }
        }
    "#;
    let out = run_script(source, |data| {
        data.http_client = Arc::new(crate::stdlib::http::ReqwestHttpClient::new(policy));
        data.auth_proxy = Arc::new(PolicyOnlyProxy(ws_policy));
        data.security_check = security.clone();
    })
    .await
    .unwrap();
    assert!(out.contains("blocked by network policy"), "{out}");
    assert!(!out.contains("secret_ssrf"), "{out}");
    assert!(
        security
            .audits()
            .iter()
            .any(|(cap, src, _)| cap == "ws.exchange" && src == "egress_guard"),
        "expected egress_guard audit: {:?}",
        security.audits()
    );

    // Also verify metadata IP & IPv6 loopback are blocked directly.
    let client = TungsteniteWsClient::new(Arc::new(NetworkPolicy::deny_private()));
    for blocked in ["wss://169.254.169.254/latest", "wss://[::1]:443/cdp"] {
        let req = WsRequest {
            url: blocked.into(),
            headers: vec![],
            subprotocols: vec![],
            messages: vec![],
            match_json: None,
            timeout_ms: 1_000,
            max_bytes: 1024,
            max_frames: 4,
            transport_policy: None,
        };
        let err = client
            .exchange(&req, &WsProgress::default())
            .await
            .unwrap_err();
        assert!(
            matches!(err, WsError::EgressDenied(_)),
            "{blocked} -> {err:?}"
        );
    }
}

#[test]
fn call_log_record_body_copy_uses_text_for_utf8() {
    let outcome = WsOutcome {
        kind: WsFrameKind::Text,
        payload: b"ok".to_vec(),
        subprotocol: None,
        skipped_frames: 0,
    };
    let outcome_res = Ok(outcome);
    let payload = super::response_payload(&outcome_res);
    let record = crate::runtime::call_log::capture(&payload, 1024, 4096, 1024);
    assert_eq!(record.body, Some(BodyCopy::Text("ok".into())));
}

#[cfg_attr(skip_http_tests, ignore = "HTTP tests disabled")]
#[tokio::test]
async fn localhost_ws_subprotocol_negotiation_max_frames_and_single_frame_too_large() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        // Case 1: Unsolicited Sec-WebSocket-Protocol when client offered none
        let (tcp, _) = listener.accept().await.unwrap();
        #[allow(clippy::result_large_err)]
        let reply_cdp =
            |_req: &tungstenite::handshake::server::Request,
             mut resp: tungstenite::handshake::server::Response| {
                resp.headers_mut()
                    .insert("sec-websocket-protocol", "cdp".parse().unwrap());
                Ok(resp)
            };
        let _ = tokio_tungstenite::accept_hdr_async(tcp, reply_cdp).await;

        // Case 2: Offered ["cdp", "v2"], server echoes "v2" -> accepted
        let (tcp, _) = listener.accept().await.unwrap();
        #[allow(clippy::result_large_err)]
        let reply_v2 = |_req: &tungstenite::handshake::server::Request,
                        mut resp: tungstenite::handshake::server::Response| {
            resp.headers_mut()
                .insert("sec-websocket-protocol", "v2".parse().unwrap());
            Ok(resp)
        };
        let mut ws = tokio_tungstenite::accept_hdr_async(tcp, reply_v2)
            .await
            .unwrap();
        let _ = ws.next().await;
        ws.send(Message::Text(Utf8Bytes::from(r#"{"id":1,"ok":true}"#)))
            .await
            .unwrap();

        // Case 3: Offered ["cdp"], server echoes unoffered "other" -> rejected
        let (tcp, _) = listener.accept().await.unwrap();
        #[allow(clippy::result_large_err)]
        let reply_other =
            |_req: &tungstenite::handshake::server::Request,
             mut resp: tungstenite::handshake::server::Response| {
                resp.headers_mut()
                    .insert("sec-websocket-protocol", "other".parse().unwrap());
                Ok(resp)
            };
        let _ = tokio_tungstenite::accept_hdr_async(tcp, reply_other).await;

        // Case 4: maxFrames exhaustion (sends 3 unmatched frames, client max_frames=2)
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let _ = ws.next().await;
        for i in 0..3 {
            let _ = ws
                .send(Message::Text(Utf8Bytes::from(format!(r#"{{"ev":{i}}}"#))))
                .await;
        }

        // Case 5: Single frame exceeds max_bytes -> tungstenite MessageTooLong -> WsError::TooLarge
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let _ = ws.next().await;
        let big = "x".repeat(256);
        let _ = ws.send(Message::Text(Utf8Bytes::from(big))).await;
    });

    let client = TungsteniteWsClient::new(Arc::new(NetworkPolicy::allow_all()));
    let allow_ws = Arc::new(HttpTransportPolicy {
        allow_insecure_http: true,
        auth_proxy_hosts: vec![],
        same_origin_redirects: false,
    });
    let base_url = format!("ws://127.0.0.1:{}/", addr.port());

    // Case 1: unsolicited subprotocol
    let req1 = WsRequest {
        url: base_url.clone(),
        headers: vec![],
        subprotocols: vec![],
        messages: vec![WsFrame::Text("hi".into())],
        match_json: None,
        timeout_ms: 2_000,
        max_bytes: 1024,
        max_frames: 4,
        transport_policy: Some(Arc::clone(&allow_ws)),
    };
    let err1 = client
        .exchange(&req1, &WsProgress::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err1, WsError::Protocol(_)),
        "unsolicited subprotocol: {err1:?}"
    );

    // Case 2: valid offered subprotocol
    let req2 = WsRequest {
        url: base_url.clone(),
        headers: vec![],
        subprotocols: vec!["cdp".into(), "v2".into()],
        messages: vec![WsFrame::Text(r#"{"id":1}"#.into())],
        match_json: None,
        timeout_ms: 2_000,
        max_bytes: 1024,
        max_frames: 4,
        transport_policy: Some(Arc::clone(&allow_ws)),
    };
    let ok2 = client
        .exchange(&req2, &WsProgress::default())
        .await
        .unwrap();
    assert_eq!(ok2.subprotocol.as_deref(), Some("v2"));

    // Case 3: unoffered subprotocol
    let req3 = WsRequest {
        url: base_url.clone(),
        headers: vec![],
        subprotocols: vec!["cdp".into()],
        messages: vec![WsFrame::Text("hi".into())],
        match_json: None,
        timeout_ms: 2_000,
        max_bytes: 1024,
        max_frames: 4,
        transport_policy: Some(Arc::clone(&allow_ws)),
    };
    let err3 = client
        .exchange(&req3, &WsProgress::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err3, WsError::Protocol(_)),
        "unoffered subprotocol: {err3:?}"
    );

    // Case 4: maxFrames exhaustion
    let mut match_json = BTreeMap::new();
    match_json.insert("id".to_string(), MatchScalar::Number(1.0));
    let req4 = WsRequest {
        url: base_url.clone(),
        headers: vec![],
        subprotocols: vec![],
        messages: vec![WsFrame::Text(r#"{"id":1}"#.into())],
        match_json: Some(match_json),
        timeout_ms: 2_000,
        max_bytes: 4096,
        max_frames: 2,
        transport_policy: Some(Arc::clone(&allow_ws)),
    };
    let err4 = client
        .exchange(&req4, &WsProgress::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err4, WsError::NoMatchingFrame { skipped: 2 }),
        "maxFrames exhaustion: {err4:?}"
    );

    // Case 5: Single frame exceeds max_bytes -> TooLarge (maps to guest RangeError)
    let req5 = WsRequest {
        url: base_url,
        headers: vec![],
        subprotocols: vec![],
        messages: vec![WsFrame::Text("hi".into())],
        match_json: None,
        timeout_ms: 2_000,
        max_bytes: 64,
        max_frames: 4,
        transport_policy: Some(allow_ws),
    };
    let progress5 = WsProgress::default();
    let err5 = client.exchange(&req5, &progress5).await.unwrap_err();
    assert!(
        matches!(err5, WsError::TooLarge { limit: 64 }),
        "single-frame MessageTooLong: {err5:?}"
    );
    assert!(
        progress5.inbound_bytes() > 0,
        "MessageTooLong must still record inbound wire bytes"
    );

    server.await.unwrap();
}

#[tokio::test]
async fn zero_ceilings_fail_fatally_and_transport_rejects_zero_bounds() {
    let client = TungsteniteWsClient::new(Arc::new(NetworkPolicy::allow_all()));
    let zero_timeout_req = WsRequest {
        url: "wss://connect.example.com/".into(),
        headers: vec![],
        subprotocols: vec![],
        messages: vec![],
        match_json: None,
        timeout_ms: 0,
        max_bytes: 1024,
        max_frames: 4,
        transport_policy: None,
    };
    assert!(matches!(
        client
            .exchange(&zero_timeout_req, &WsProgress::default())
            .await
            .unwrap_err(),
        WsError::RangeError(_)
    ));

    let zero_bytes_req = WsRequest {
        timeout_ms: 1_000,
        max_bytes: 0,
        ..zero_timeout_req
    };
    assert!(matches!(
        client
            .exchange(&zero_bytes_req, &WsProgress::default())
            .await
            .unwrap_err(),
        WsError::RangeError(_)
    ));

    // A zero host ceiling must trap fatally (not catchable by guest try/catch).
    let src = r#"
        import { exchange } from "submilli:ws";
        function main(): string {
            try {
                exchange("wss://connect.example.com/", "hi");
                return "unexpected_ok";
            } catch (e) {
                return "caught:" + e.name;
            }
        }
    "#;
    let err_timeout = run_script(src, |data| {
        data.ws_max_timeout_ms = 0;
    })
    .await
    .unwrap_err();
    assert!(
        err_timeout.contains("timeout cap must be at least 1 ms"),
        "expected fatal timeout cap error, got: {err_timeout}"
    );

    let err_bytes = run_script(src, |data| {
        data.ws_max_response_size = 0;
    })
    .await
    .unwrap_err();
    assert!(
        err_bytes.contains("response size cap must be at least 1 byte"),
        "expected fatal response cap error, got: {err_bytes}"
    );

    for over_cap in [MAX_WS_RESPONSE_SIZE + 1, u64::MAX] {
        let err_over = run_script(src, |data| {
            data.ws_max_response_size = over_cap;
        })
        .await
        .unwrap_err();
        assert!(
            err_over.contains("response size cap must not exceed"),
            "expected fatal uncaught error for ws_max_response_size={over_cap}, got: {err_over}"
        );

        let client = TungsteniteWsClient::new(Arc::new(NetworkPolicy::deny_private()));
        let req = WsRequest {
            url: "wss://connect.example.com/".into(),
            headers: vec![],
            subprotocols: vec![],
            messages: vec![],
            match_json: None,
            timeout_ms: 1_000,
            max_bytes: over_cap,
            max_frames: 4,
            transport_policy: None,
        };
        let client_err = client
            .exchange(&req, &WsProgress::default())
            .await
            .unwrap_err();
        assert!(
            matches!(client_err, WsError::RangeError(_)),
            "expected RangeError for max_bytes={over_cap}, got: {client_err:?}"
        );
    }
}

#[tokio::test]
async fn guest_validation_checks_options_bounds_and_match_json_rejections() {
    let mock = MockWsClient::new(|_req, _progress| {
        Ok(WsOutcome {
            kind: WsFrameKind::Text,
            payload: b"ok".to_vec(),
            subprotocol: None,
            skipped_frames: 0,
        })
    });
    let src = r#"
        import { exchange, type MatchValue } from "submilli:ws";

        class GetterObj {
            get a(): number { return 1; }
        }

        class OptsWithGetter {
            get timeoutMs(): number { return 500; }
        }

        class OptsWithPrivate {
            maxFrames: number = 4;
            private readonly timeoutMs: string = "not-a-number";
            read(): string { return this.timeoutMs; }
        }

        function expectErr(expectedName: string, fn: () => void, label: string): void {
            let got = "none";
            let msg = "";
            try {
                fn();
            } catch (e) {
                got = e.name;
                msg = e.message;
            }
            assert(got === expectedName, label + ": expected " + expectedName + ", got " + got + " (" + msg + ")");
            assert(!msg.includes("AnyRef"), label + ": leaked AnyRef in " + msg);
        }

        function main(): string {
            const url = "wss://connect.example.com/";

            // Numeric bounds: 0, -1, 1.5, NaN, Infinity, ceiling+1
            for (const bad of [0, -1, 1.5, NaN, Infinity]) {
                expectErr("RangeError", () => { exchange(url, "a", { timeoutMs: bad }); }, "timeoutMs " + bad.toString());
                expectErr("RangeError", () => { exchange(url, "a", { maxBytes: bad }); }, "maxBytes " + bad.toString());
                expectErr("RangeError", () => { exchange(url, "a", { maxFrames: bad }); }, "maxFrames " + bad.toString());
            }
            expectErr("RangeError", () => { exchange(url, "a", { timeoutMs: 1001 }); }, "timeoutMs > ceiling");
            expectErr("RangeError", () => { exchange(url, "a", { maxBytes: 4097 }); }, "maxBytes > ceiling");
            expectErr("RangeError", () => { exchange(url, "a", { maxFrames: 1025 }); }, "maxFrames > ceiling");

            // URL > 8 KiB
            expectErr("RangeError", () => { exchange("wss://connect.example.com/" + "a".repeat(8192), "a"); }, "url > 8 KiB");

            // Messages > 16 and > 1 MiB
            const tooManyMsgs: string[] = [];
            for (let i = 0; i < 17; i++) tooManyMsgs.push("x");
            expectErr("RangeError", () => { exchange(url, tooManyMsgs); }, "messages > 16");
            expectErr("RangeError", () => { exchange(url, "x".repeat(1_048_577)); }, "messages > 1 MiB");

            // Headers > 64
            const tooManyHeaders = new Map<string, string>();
            for (let i = 0; i < 65; i++) tooManyHeaders.set("X-H-" + i.toString(), "v");
            expectErr("RangeError", () => { exchange(url, "a", { headers: tooManyHeaders }); }, "headers > 64");

            // Subprotocols > 16 and > 256 B
            const tooManyProtos: string[] = [];
            for (let i = 0; i < 17; i++) tooManyProtos.push("p" + i.toString());
            expectErr("RangeError", () => { exchange(url, "a", { subprotocols: tooManyProtos }); }, "subprotocols > 16");
            expectErr("RangeError", () => { exchange(url, "a", { subprotocols: ["p".repeat(257)] }); }, "subprotocol > 256 B");

            // matchJson bounds and invalid shapes
            const tooManyKeys: Record<string, MatchValue> = {};
            for (let i = 0; i < 17; i++) tooManyKeys["k" + i.toString()] = i;
            expectErr("RangeError", () => { exchange(url, "a", { matchJson: tooManyKeys }); }, "matchJson > 16");
            expectErr("RangeError", () => { exchange(url, "a", { matchJson: { big: "a".repeat(4097) } }); }, "matchJson > 4 KiB");
            expectErr("TypeError", () => { exchange(url, "a", { matchJson: { n: Infinity } }); }, "matchJson Infinity");
            expectErr("TypeError", () => { exchange(url, "a", { matchJson: { u: undefined as unknown as MatchValue } }); }, "matchJson undefined");
            expectErr("TypeError", () => { exchange(url, "a", { matchJson: { nested: {} as unknown as MatchValue } }); }, "matchJson nested");
            expectErr("TypeError", () => { exchange(url, "a", { matchJson: new GetterObj() as unknown as Record<string, MatchValue> }); }, "matchJson accessor");
            expectErr("TypeError", () => { exchange(url, "a", { matchJson: { tag: "\uD800" } }); }, "matchJson lone surrogate value");
            const badKeyObj: Record<string, MatchValue> = {};
            badKeyObj["\uD800"] = 1;
            expectErr("TypeError", () => { exchange(url, "a", { matchJson: badKeyObj }); }, "matchJson lone surrogate key");

            // ExchangeOptions must be a plain data object (rejects class instances with getters or private fields)
            expectErr("TypeError", () => { exchange(url, "a", new OptsWithGetter()); }, "options class getter");
            expectErr("TypeError", () => { exchange(url, "a", new OptsWithPrivate()); }, "options class private");

            return "all_validated";
        }
    "#;
    let out = run_script(src, |data| {
        data.ws_max_timeout_ms = 1_000;
        data.ws_max_response_size = 4_096;
        data.ws_client = Some(Arc::clone(&mock) as Arc<dyn WsClient>);
    })
    .await
    .unwrap();
    assert_eq!(out, "all_validated");
    assert_eq!(
        mock.calls().len(),
        0,
        "rejected arguments must never invoke WsClient"
    );
}

#[tokio::test]
async fn host_abi_read_options_and_string_len_reject_wrong_types_cleanly() {
    use crate::runtime::host::{
        string_code_unit_len, write_boxed_number_struct, write_submilli_string_struct,
    };
    use crate::stdlib::abi;
    use wasmtime::{FuncType, Val};

    let cfg = RuntimeConfig::default();
    let engine = cfg.engine().expect("engine");
    let data = StoreData::with_vfs("ws-abi".into(), Vfs::tempdir().expect("tempdir"));
    let mut store = cfg.store_async(&engine, data).expect("store");
    let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
    install_runtime_async(&mut linker, &mut store)
        .await
        .expect("install");

    let run_checks = wasmtime::Func::new(
        &mut store,
        FuncType::new(&engine, [], []),
        |mut caller, _params, _results| {
            let assert_type_err = |res: wasmtime::Result<()>, label: &str| {
                let err = res.expect_err(label);
                let msg = format!("{err:#}");
                assert!(
                    err.downcast_ref::<crate::runtime::host::TypeError>()
                        .is_some(),
                    "{label}: expected TypeError, got {msg}"
                );
                assert!(!msg.contains("AnyRef"), "{label}: leaked AnyRef in {msg}");
            };

            // options = null / 123 / "bad"
            let null_val = Val::AnyRef(None);
            let num_val = Val::AnyRef(Some(
                write_boxed_number_struct(&mut caller, 123.0)?.to_anyref(),
            ));
            let str_val = Val::AnyRef(Some(
                write_submilli_string_struct(&mut caller, "bad")?.to_anyref(),
            ));
            assert_type_err(
                super::read_options(&mut caller, &null_val).map(|_| ()),
                "options null",
            );
            assert_type_err(
                super::read_options(&mut caller, &num_val).map(|_| ()),
                "options number",
            );
            assert_type_err(
                super::read_options(&mut caller, &str_val).map(|_| ()),
                "options string",
            );

            // string_code_unit_len on a boxed number (wrong struct type) must return TypeError
            assert_type_err(
                string_code_unit_len(&mut caller, &num_val, "ws.exchange (url)").map(|_| ()),
                "string_code_unit_len on boxed number",
            );

            // { timeoutMs: "500" }, { maxBytes: "100" }, { maxFrames: "2" }
            for field in ["timeoutMs", "maxBytes", "maxFrames"] {
                let s = Val::AnyRef(Some(
                    write_submilli_string_struct(&mut caller, "500")?.to_anyref(),
                ));
                let mut fields = BTreeMap::new();
                fields.insert(field.to_string(), s);
                let obj = abi::new_object(&mut caller, fields)?;
                assert_type_err(super::read_options(&mut caller, &obj).map(|_| ()), field);
            }

            // { headers: {} } (plain object instead of Map)
            let empty_obj = abi::new_object(&mut caller, BTreeMap::new())?;
            let mut bad_fields = BTreeMap::new();
            bad_fields.insert("headers".to_string(), empty_obj);
            let bad_headers = abi::new_object(&mut caller, bad_fields)?;
            assert_type_err(
                super::read_options(&mut caller, &bad_headers).map(|_| ()),
                "headers non-Map",
            );

            Ok(())
        },
    );
    run_checks
        .call_async(&mut store, &[], &mut [])
        .await
        .expect("host boundary checks passed");
}

struct DenyAndRecordCheck {
    seen: Mutex<Vec<(String, serde_json::Value)>>,
}

impl SecurityCheck for DenyAndRecordCheck {
    fn check(&self, _caller: &str, capability: &str, metadata: &serde_json::Value) -> CheckOutcome {
        self.seen
            .lock()
            .unwrap()
            .push((capability.to_string(), metadata.clone()));
        CheckOutcome::Deny {
            reason: "denied by test policy".into(),
            rule: None,
        }
    }
}

#[tokio::test]
async fn capability_denial_blocks_transport_and_context_has_exact_fields() {
    let mock = MockWsClient::new(|_req, _progress| {
        panic!("WsClient must never run when capability is denied");
    });
    let checker = Arc::new(DenyAndRecordCheck {
        seen: Mutex::new(Vec::new()),
    });
    let src = r#"
        import { exchange } from "submilli:ws";
        function main(): string {
            const headers = new Map<string, string>();
            headers.set("Authorization", "Bearer top_secret_token");
            try {
                exchange("wss://CONNECT.browserbase.com./cdp?apiKey=secret123", "hello", {
                    headers,
                    timeoutMs: 2500,
                });
                return "unexpected";
            } catch (e) {
                return e.name;
            }
        }
    "#;
    let out = run_script(src, |data| {
        data.security_check = Arc::clone(&checker) as Arc<dyn SecurityCheck>;
        data.ws_client = Some(Arc::clone(&mock) as Arc<dyn WsClient>);
    })
    .await
    .unwrap();
    assert_eq!(out, "PermissionDeniedError");
    assert_eq!(mock.calls().len(), 0);
    let seen = checker.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "ws.exchange");
    let obj = seen[0].1.as_object().unwrap();
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "host",
            "message_count",
            "path",
            "payload_bytes",
            "protocol",
            "timeout_ms"
        ]
    );
    assert_eq!(obj["host"], "connect.browserbase.com");
    assert_eq!(obj["path"], "/cdp");
    assert_eq!(obj["protocol"], "wss");
    assert_eq!(obj["message_count"], 1);
    assert_eq!(obj["payload_bytes"], 5);
    assert_eq!(obj["timeout_ms"], 2500);
}

#[tokio::test]
async fn guest_too_large_maps_to_range_error_and_replays_binary_and_range_error() {
    let history = InMemoryHistory::new();
    let calls = Arc::new(Mutex::new(0usize));
    let calls_live = Arc::clone(&calls);
    let mock = MockWsClient::new(move |req, _progress| {
        *calls_live.lock().unwrap() += 1;
        if req.url.ends_with("/bin") {
            Ok(WsOutcome {
                kind: WsFrameKind::Binary,
                payload: vec![10, 20, 30],
                subprotocol: Some("proto-bin".into()),
                skipped_frames: 1,
            })
        } else {
            Err(WsError::TooLarge { limit: 64 })
        }
    });

    let src = r#"
        import { exchange } from "submilli:ws";
        function main(): string {
            const bin = exchange("wss://connect.example.com/bin", new Uint8Array([1, 2]));
            let errName = "none";
            try {
                exchange("wss://connect.example.com/big", "x");
            } catch (e) {
                errName = e.name;
            }
            const bytes = bin.bytes ?? new Uint8Array(0);
            return bin.kind + "|" + bytes.length.toString() + "|" + (bin.subprotocol ?? "") + "|" + errName;
        }
    "#;

    let live = run_script(src, |data| {
        data.ws_client = Some(Arc::clone(&mock) as Arc<dyn WsClient>);
        data.effects = Some(Arc::clone(&history) as Arc<dyn EffectHistory>);
    })
    .await
    .unwrap();
    assert_eq!(live, "binary|3|proto-bin|RangeError");
    assert_eq!(*calls.lock().unwrap(), 2);

    // Replay with panicking transport proves both binary outcome and RangeError replay from history.
    history.reset_for_replay();
    let panic_mock = MockWsClient::new(|_req, _progress| {
        panic!("transport must not be called during durable replay");
    });
    let replayed = run_script(src, |data| {
        data.ws_client = Some(Arc::clone(&panic_mock) as Arc<dyn WsClient>);
        data.effects = Some(Arc::clone(&history) as Arc<dyn EffectHistory>);
    })
    .await
    .unwrap();
    assert_eq!(replayed, live);
}

#[cfg_attr(skip_http_tests, ignore = "HTTP tests disabled")]
#[tokio::test]
async fn localhost_ws_skips_binary_and_non_json_handles_utf8_proto_errors_and_ping_flood() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        // Case 1: Binary frame + non-JSON text frame skipped under matchJson, then matching JSON
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let _ = ws.next().await;
        ws.send(Message::Binary(vec![0, 1, 2, 3, 4].into()))
            .await
            .unwrap();
        ws.send(Message::Text(Utf8Bytes::from("not-json-at-all")))
            .await
            .unwrap();
        ws.send(Message::Text(Utf8Bytes::from(r#"{"id":1,"ok":true}"#)))
            .await
            .unwrap();

        // Case 2: Invalid UTF-8 text frame (raw RFC 6455 FIN+text, len 2, 0xFF 0xFE)
        let (tcp, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let mut raw_stream = ws.into_inner();
        let _ = raw_stream.write_all(&[0x81, 0x02, 0xFF, 0xFE]).await;
        let _ = raw_stream.flush().await;

        // Case 3: Duplicate Sec-WebSocket-Protocol headers on 101
        let (tcp, _) = listener.accept().await.unwrap();
        #[allow(clippy::result_large_err)]
        let dup_proto =
            |_req: &tungstenite::handshake::server::Request,
             mut resp: tungstenite::handshake::server::Response| {
                resp.headers_mut()
                    .append("sec-websocket-protocol", "cdp".parse().unwrap());
                resp.headers_mut()
                    .append("sec-websocket-protocol", "v2".parse().unwrap());
                Ok(resp)
            };
        let _ = tokio_tungstenite::accept_hdr_async(tcp, dup_proto).await;

        // Case 4: Omitted Sec-WebSocket-Protocol when client offered subprotocols
        let (tcp, _) = listener.accept().await.unwrap();
        let _ = tokio_tungstenite::accept_async(tcp).await;

        // Case 5: > 64 Ping control-frame flood (65 pings)
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let _ = ws.next().await;
        for _ in 0..65 {
            if ws.send(Message::Ping(vec![1].into())).await.is_err() {
                break;
            }
        }
        // Keep the peer open while the client flushes Pongs and rejects ping #65.
        while let Some(Ok(_)) = ws.next().await {}

        // Case 6: Zero-payload continuation-frame flood ([0x01, 0x00] + [0x00, 0x00] * 70_000)
        let (tcp, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let mut raw_stream = ws.into_inner();
        let mut flood = Vec::with_capacity(2 + 70_000 * 2);
        flood.extend_from_slice(&[0x01, 0x00]);
        for _ in 0..70_000 {
            flood.extend_from_slice(&[0x00, 0x00]);
        }
        let _ = raw_stream.write_all(&flood).await;
        let _ = raw_stream.flush().await;
    });

    let client = TungsteniteWsClient::new(Arc::new(NetworkPolicy::allow_all()));
    let allow_ws = Arc::new(HttpTransportPolicy {
        allow_insecure_http: true,
        auth_proxy_hosts: vec![],
        same_origin_redirects: false,
    });
    let base_url = format!("ws://127.0.0.1:{}/", addr.port());

    // Case 1: binary & non-JSON skipped; json_inspected_bytes excludes binary frame
    let mut matcher = BTreeMap::new();
    matcher.insert("id".into(), MatchScalar::Number(1.0));
    let req1 = WsRequest {
        url: base_url.clone(),
        headers: vec![],
        subprotocols: vec![],
        messages: vec![WsFrame::Text(r#"{"id":1}"#.into())],
        match_json: Some(matcher),
        timeout_ms: 2_000,
        max_bytes: 4096,
        max_frames: 8,
        transport_policy: Some(Arc::clone(&allow_ws)),
    };
    let progress1 = WsProgress::default();
    let ok1 = client.exchange(&req1, &progress1).await.unwrap();
    assert_eq!(ok1.skipped_frames, 2);
    assert_eq!(ok1.payload, br#"{"id":1,"ok":true}"#);
    // Wire bytes include HTTP 101 handshake + frame headers + 38 payload bytes; only text (15 + 18 = 33) inspected as JSON.
    assert!(
        progress1.inbound_bytes() >= 38,
        "expected wire bytes >= 38, got {}",
        progress1.inbound_bytes()
    );
    assert_eq!(progress1.json_inspected_bytes(), 33);

    // Case 2: invalid UTF-8 text frame -> scrubbed WsError::Protocol + inbound wire bytes recorded
    let req2 = WsRequest {
        url: base_url.clone(),
        headers: vec![],
        subprotocols: vec![],
        messages: vec![],
        match_json: None,
        timeout_ms: 2_000,
        max_bytes: 4096,
        max_frames: 4,
        transport_policy: Some(Arc::clone(&allow_ws)),
    };
    let progress2 = WsProgress::default();
    let err2 = client.exchange(&req2, &progress2).await.unwrap_err();
    assert!(
        matches!(err2, WsError::Protocol(_)),
        "invalid utf8: {err2:?}"
    );
    assert!(!err2.to_string().contains("127.0.0.1"));
    assert!(
        progress2.inbound_bytes() > 0,
        "invalid UTF-8 frame must still record inbound wire bytes"
    );

    // Case 3: duplicate Sec-WebSocket-Protocol
    let req3 = WsRequest {
        url: base_url.clone(),
        headers: vec![],
        subprotocols: vec!["cdp".into(), "v2".into()],
        messages: vec![],
        match_json: None,
        timeout_ms: 2_000,
        max_bytes: 4096,
        max_frames: 4,
        transport_policy: Some(Arc::clone(&allow_ws)),
    };
    let err3 = client
        .exchange(&req3, &WsProgress::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err3, WsError::Protocol(_)),
        "duplicate subprotocol: {err3:?}"
    );

    // Case 4: omitted Sec-WebSocket-Protocol when offered
    let err4 = client
        .exchange(&req3, &WsProgress::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err4, WsError::Protocol(_)),
        "omitted subprotocol: {err4:?}"
    );

    // Case 5: > 64 Ping flood -> WsError::Protocol
    let req5 = WsRequest {
        url: base_url.clone(),
        headers: vec![],
        subprotocols: vec![],
        messages: vec![WsFrame::Text("go".into())],
        match_json: None,
        timeout_ms: 2_000,
        max_bytes: 4096,
        max_frames: 4,
        transport_policy: Some(Arc::clone(&allow_ws)),
    };
    let err5 = client
        .exchange(&req5, &WsProgress::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err5, WsError::Protocol(_)),
        "ping flood must be rejected: {err5:?}"
    );

    // Case 6: Zero-payload continuation-frame flood -> aborted by wire framing limit with fuel bytes recorded
    let req6 = WsRequest {
        url: base_url,
        headers: vec![],
        subprotocols: vec![],
        messages: vec![],
        match_json: None,
        timeout_ms: 5_000,
        max_bytes: 64,
        max_frames: 4,
        transport_policy: Some(allow_ws),
    };
    let progress6 = WsProgress::default();
    let err6 = client.exchange(&req6, &progress6).await.unwrap_err();
    assert!(
        matches!(&err6, WsError::Protocol(msg) if msg.contains("wire framing limit")),
        "zero-byte continuation flood must hit wire framing limit, got: {err6:?}"
    );
    assert!(
        progress6.inbound_bytes() > 128 * 1024,
        "expected wire flood bytes recorded, got {}",
        progress6.inbound_bytes()
    );

    server.await.unwrap();
}

#[cfg_attr(skip_http_tests, ignore = "HTTP tests disabled")]
#[tokio::test]
async fn localhost_ws_handles_max_u64_frame_header_and_multi_frame_or_fragmented_too_large() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        // Case 1: 10-byte RFC 6455 binary frame header claiming 2^63 bytes ([0x82, 0x7F, 0x80, 0..0])
        let (tcp, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let mut raw_stream = ws.into_inner();
        let _ = raw_stream
            .write_all(&[0x82, 0x7F, 0x80, 0, 0, 0, 0, 0, 0, 0])
            .await;
        let _ = raw_stream.flush().await;

        // Case 2: 10-byte RFC 6455 binary frame header claiming u64::MAX bytes
        let (tcp, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let mut raw_stream = ws.into_inner();
        let _ = raw_stream
            .write_all(&[0x82, 0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF])
            .await;
        let _ = raw_stream.flush().await;

        // Case 3: Two 200 KiB frames under `matchJson` with `maxBytes = 256 KiB`
        // (400 KiB > 256 KiB + 128 KiB wire overhead allowance; must still report TooLarge, not wire framing limit)
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let pad = "a".repeat(200 * 1024);
        ws.send(Message::Text(Utf8Bytes::from(format!(
            r#"{{"id":2,"pad":"{pad}"}}"#
        ))))
        .await
        .unwrap();
        let _ = ws
            .send(Message::Text(Utf8Bytes::from(format!(
                r#"{{"id":1,"pad":"{pad}"}}"#
            ))))
            .await;

        // Case 4: Fragmented 400 KiB binary message (two 200 KiB RFC 6455 fragments) with `maxBytes = 256 KiB`
        let (tcp, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let mut raw_stream = ws.into_inner();
        let frag_len: u64 = 200 * 1024;
        let payload = vec![b'x'; frag_len as usize];
        // Fragment 1: FIN=0, opcode=2 (binary), 64-bit length = 204_800
        let mut frag1 = Vec::with_capacity(10 + payload.len());
        frag1.extend_from_slice(&[0x02, 0x7F]);
        frag1.extend_from_slice(&frag_len.to_be_bytes());
        frag1.extend_from_slice(&payload);
        // Fragment 2: FIN=1, opcode=0 (continuation), 64-bit length = 204_800
        let mut frag2 = Vec::with_capacity(10 + payload.len());
        frag2.extend_from_slice(&[0x80, 0x7F]);
        frag2.extend_from_slice(&frag_len.to_be_bytes());
        frag2.extend_from_slice(&payload);
        let _ = raw_stream.write_all(&frag1).await;
        let _ = raw_stream.write_all(&frag2).await;
        let _ = raw_stream.flush().await;
    });

    let client = TungsteniteWsClient::new(Arc::new(NetworkPolicy::allow_all()));
    let allow_ws = Arc::new(HttpTransportPolicy {
        allow_insecure_http: true,
        auth_proxy_hosts: vec![],
        same_origin_redirects: false,
    });
    let base_url = format!("ws://127.0.0.1:{}/", addr.port());

    // Cases 1 & 2: 2^63 and u64::MAX 10-byte headers against MAX_WS_RESPONSE_SIZE never panic BytesMut::reserve
    for label in ["2^63", "u64::MAX"] {
        let req = WsRequest {
            url: base_url.clone(),
            headers: vec![],
            subprotocols: vec![],
            messages: vec![],
            match_json: None,
            timeout_ms: 2_000,
            max_bytes: MAX_WS_RESPONSE_SIZE,
            max_frames: 4,
            transport_policy: Some(Arc::clone(&allow_ws)),
        };
        let progress = WsProgress::default();
        let err = client.exchange(&req, &progress).await.unwrap_err();
        assert!(
            matches!(
                err,
                WsError::TooLarge {
                    limit: MAX_WS_RESPONSE_SIZE
                }
            ),
            "{label} frame header must return TooLarge without panicking, got: {err:?}"
        );
        assert!(progress.inbound_bytes() > 0);
    }

    // Case 3: Cumulative multi-frame overflow > maxBytes + 128 KiB still maps to WsError::TooLarge (RangeError)
    let limit = 256 * 1024;
    let mut matcher = BTreeMap::new();
    matcher.insert("id".into(), MatchScalar::Number(1.0));
    let req_multi = WsRequest {
        url: base_url.clone(),
        headers: vec![],
        subprotocols: vec![],
        messages: vec![],
        match_json: Some(matcher),
        timeout_ms: 5_000,
        max_bytes: limit,
        max_frames: 8,
        transport_policy: Some(Arc::clone(&allow_ws)),
    };
    let progress_multi = WsProgress::default();
    let err_multi = client
        .exchange(&req_multi, &progress_multi)
        .await
        .unwrap_err();
    assert!(
        matches!(err_multi, WsError::TooLarge { limit: l } if l == limit),
        "multi-frame maxBytes overflow must return TooLarge, got: {err_multi:?}"
    );
    assert!(progress_multi.inbound_bytes() >= 400 * 1024);

    // Case 4: Fragmented single-message overflow > maxBytes + 128 KiB still maps to WsError::TooLarge (RangeError)
    let req_frag = WsRequest {
        url: base_url,
        headers: vec![],
        subprotocols: vec![],
        messages: vec![],
        match_json: None,
        timeout_ms: 5_000,
        max_bytes: limit,
        max_frames: 4,
        transport_policy: Some(allow_ws),
    };
    let progress_frag = WsProgress::default();
    let err_frag = client
        .exchange(&req_frag, &progress_frag)
        .await
        .unwrap_err();
    assert!(
        matches!(err_frag, WsError::TooLarge { limit: l } if l == limit),
        "fragmented message maxBytes overflow must return TooLarge, got: {err_frag:?}"
    );
    assert!(progress_frag.inbound_bytes() >= 400 * 1024);

    server.await.unwrap();
}
