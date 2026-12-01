//! Transport layer for `submilli:ws` — the embedder-facing [`WsClient`] trait,
//! the default `tokio-tungstenite` + `tokio-rustls` client with SSRF DNS pinning,
//! RFC 6455 §4.1 handshake validation, declarative JSON reply matching, and
//! scrubbed error mapping. No Wasm ABI here; host functions live in [`super`].

use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _};
use http::header::{HeaderName, HeaderValue};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::error::CapacityError;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message, Utf8Bytes};
use url::{Host, Url};

use crate::stdlib::dot_segments::refuse_dot_segments;
use crate::stdlib::http::policy::ResolveFailure;
use crate::stdlib::http::transport::Deadline;
use crate::stdlib::http::{HttpTransportPolicy, NetworkPolicy, TransportPolicyError};
use crate::stdlib::url::host_without_trailing_dots;

/// Maximum ping + pong control frames tolerated in one exchange before aborting.
const MAX_CONTROL_FRAMES: u32 = 64;
/// Upper bound on sending the graceful close frame after a reply has matched.
const CLOSE_FLUSH_CAP: Duration = Duration::from_millis(250);
/// Per-address TCP connect slice when trying multiple resolved addresses so a
/// blackholed IPv6 route does not starve IPv4 for the entire exchange deadline.
const PER_ADDR_CONNECT_CAP: Duration = Duration::from_secs(5);
/// Maximum follow-up steps allowed in one multi-step exchange (8 steps total including initial).
pub(crate) const MAX_FOLLOW_UPS: usize = 7;
/// Maximum total outbound messages across initial frames and follow-up steps.
pub(crate) const MAX_OUTBOUND_MESSAGES: usize = 16;
/// Maximum total outbound payload bytes across initial frames and follow-up steps.
pub(crate) const MAX_OUTBOUND_BYTES: usize = 1_048_576;
/// Maximum dot-separated path segments allowed in `followUps[i].injectJson`.
pub(crate) const MAX_JSON_PATH_SEGMENTS: usize = 8;
/// Maximum byte length of a single string scalar extracted by `injectJson`.
pub(crate) const MAX_INJECT_VALUE_BYTES: usize = 4_096;

/// Headers managed by the WebSocket handshake or HTTP/1.1 framing that caller
/// code must not override.
const RESERVED_HEADERS: &[&str] = &[
    "host",
    "upgrade",
    "connection",
    "sec-websocket-key",
    "sec-websocket-version",
    "sec-websocket-accept",
    "sec-websocket-extensions",
    "sec-websocket-protocol",
    "content-length",
    "transfer-encoding",
    "te",
    "trailer",
    "keep-alive",
    "proxy-connection",
];

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum WsFrame {
    Text(String),
    Binary(#[serde(with = "crate::runtime::effects::binary")] Vec<u8>),
}

impl WsFrame {
    pub fn byte_len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Binary(bytes) => bytes.len(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum WsFrameKind {
    Text,
    Binary,
}

impl WsFrameKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Binary => "binary",
        }
    }
}

/// Scalar JSON value used by `options.matchJson`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum MatchScalar {
    String(String),
    Number(f64),
    Bool(bool),
    Null,
}

impl MatchScalar {
    /// Compare against a parsed `serde_json::Value` using JSON scalar equality
    /// where integers and equivalent floats compare equal (`1 == 1.0`, `-0.0 == 0.0`)
    /// without losing precision for integers outside IEEE-754 exact integer range.
    pub fn matches_json(&self, value: &serde_json::Value) -> bool {
        match (self, value) {
            (Self::Null, serde_json::Value::Null) => true,
            (Self::Bool(a), serde_json::Value::Bool(b)) => a == b,
            (Self::String(a), serde_json::Value::String(b)) => a == b,
            (Self::Number(expected), serde_json::Value::Number(actual)) => {
                numbers_equal(*expected, actual)
            }
            _ => false,
        }
    }
}

fn numbers_equal(expected: f64, actual: &serde_json::Number) -> bool {
    if !expected.is_finite() {
        return false;
    }
    // Preserve exact integer comparison when `actual` is an integer whose magnitude
    // exceeds f64's 2^53 exact integer range.
    if let Some(i) = actual.as_i64() {
        if expected.fract() != 0.0 {
            return false;
        }
        // `expected` is finite and integral; compare exact integer values when in i64 range.
        if (-9_007_199_254_740_992.0..=9_007_199_254_740_992.0).contains(&expected) {
            return (expected as i64) == i;
        }
        // Beyond 2^53, check exactness: convert `i` to f64 and verify round-trip back to `i`.
        let as_f64 = i as f64;
        return as_f64 == expected && (as_f64 as i128) == i128::from(i);
    }
    if let Some(u) = actual.as_u64() {
        if expected < 0.0 || expected.fract() != 0.0 {
            return false;
        }
        if expected <= 9_007_199_254_740_992.0 {
            return (expected as u64) == u;
        }
        let as_f64 = u as f64;
        return as_f64 == expected && (as_f64 as u128) == u128::from(u);
    }
    actual.as_f64().is_some_and(|f| f == expected)
}

pub(crate) fn matches_json_object(
    matcher: &BTreeMap<String, MatchScalar>,
    value: &serde_json::Value,
) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    matcher.iter().all(|(key, expected)| {
        obj.get(key)
            .is_some_and(|actual| expected.matches_json(actual))
    })
}

/// One bounded follow-up send/receive step executed on the same WebSocket connection.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WsFollowUp {
    pub message: WsFrame,
    pub match_json: Option<BTreeMap<String, MatchScalar>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inject_json: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_step: Option<u32>,
}

/// One matched reply captured during a multi-step exchange.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WsReply {
    pub kind: WsFrameKind,
    #[serde(with = "crate::runtime::effects::binary")]
    pub payload: Vec<u8>,
    pub skipped_frames: u32,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct WsRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub subprotocols: Vec<String>,
    pub messages: Vec<WsFrame>,
    pub match_json: Option<BTreeMap<String, MatchScalar>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub follow_ups: Vec<WsFollowUp>,
    pub timeout_ms: u64,
    pub max_bytes: u64,
    pub max_frames: u32,
    #[serde(skip)]
    pub transport_policy: Option<Arc<HttpTransportPolicy>>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WsOutcome {
    pub kind: WsFrameKind,
    #[serde(with = "crate::runtime::effects::binary")]
    pub payload: Vec<u8>,
    pub subprotocol: Option<String>,
    pub skipped_frames: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<WsReply>,
}

/// Progress counters observed across an exchange so host fuel settles inbound
/// bytes and parsed JSON bytes on both `Ok` and `Err` outcomes without bloating
/// [`WsOutcome`].
#[derive(Default)]
pub struct WsProgress {
    inbound_bytes: AtomicU64,
    json_inspected_bytes: AtomicU64,
}

impl WsProgress {
    pub fn record_inbound(&self, bytes: u64) {
        self.inbound_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn record_json_inspected(&self, bytes: u64) {
        self.json_inspected_bytes
            .fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn inbound_bytes(&self) -> u64 {
        self.inbound_bytes.load(Ordering::Relaxed)
    }

    pub fn json_inspected_bytes(&self) -> u64 {
        self.json_inspected_bytes.load(Ordering::Relaxed)
    }
}

/// Scrubbed WebSocket transport error. Never embeds raw URLs, query strings,
/// headers, peer close reasons, or raw `tungstenite::Error` messages.
#[derive(Debug)]
pub enum WsError {
    TypeError(String),
    RangeError(String),
    Policy(TransportPolicyError),
    EgressDenied(String),
    Timeout,
    TooLarge { limit: u64 },
    HandshakeStatus(u16),
    Protocol(String),
    Network(String),
    ClosedBeforeReply { code: Option<u16> },
    NoMatchingFrame { skipped: u32 },
    Internal(String),
}

impl WsError {
    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::TypeError(_) => "type-error",
            Self::RangeError(_) => "range-error",
            Self::Policy(_) => "policy",
            Self::EgressDenied(_) => "egress-denied",
            Self::Timeout => "timeout",
            Self::TooLarge { .. } => "too-large",
            Self::HandshakeStatus(_) => "handshake-status",
            Self::Protocol(_) => "protocol",
            Self::Network(_) => "network",
            Self::ClosedBeforeReply { .. } => "closed-before-reply",
            Self::NoMatchingFrame { .. } => "no-matching-frame",
            Self::Internal(_) => "internal",
        }
    }
}

impl std::fmt::Display for WsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TypeError(msg) | Self::RangeError(msg) | Self::Protocol(msg) => f.write_str(msg),
            Self::Policy(error) => error.fmt(f),
            Self::EgressDenied(msg) | Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::Timeout => f.write_str("WebSocket exchange timed out"),
            Self::TooLarge { limit } => {
                write!(f, "WebSocket response exceeded limit of {limit} bytes")
            }
            Self::HandshakeStatus(status) => {
                write!(f, "WebSocket handshake rejected with HTTP {status}")
            }
            Self::ClosedBeforeReply { code: Some(code) } => {
                write!(
                    f,
                    "WebSocket peer closed connection before a matching reply (code {code})"
                )
            }
            Self::ClosedBeforeReply { code: None } => {
                f.write_str("WebSocket peer closed connection before a matching reply")
            }
            Self::NoMatchingFrame { skipped } => {
                write!(
                    f,
                    "no WebSocket frame matched matchJson after inspecting {skipped} frames"
                )
            }
            Self::Internal(msg) => write!(f, "internal WebSocket transport error: {msg}"),
        }
    }
}

impl std::error::Error for WsError {}

/// Embedder-supplied single-shot WebSocket RPC transport.
///
/// Implementations that replace [`TungsteniteWsClient`] MUST uphold the same
/// security, resource-bound, and accounting invariants:
///
/// 1. **Scheme & auth-proxy policy:** Enforce `req.transport_policy` when present,
///    and fail closed to `wss://` (refusing plaintext `ws://`) when `transport_policy`
///    is `None` or forbids insecure schemes. Never allow `ws://` to `auth_proxy_hosts`.
/// 2. **Egress / SSRF protection:** Enforce the embedder's [`NetworkPolicy`] (pinning
///    TCP dials to the resolved permitted IP addresses) and report blocked destinations
///    as [`WsError::EgressDenied`] so the host records an `egress_guard` audit event.
/// 3. **No redirects:** Refuse HTTP `3xx` upgrade responses (returning
///    [`WsError::HandshakeStatus`]) rather than following `Location`.
/// 4. **Strict bounds:** Reject `req.timeout_ms == 0` or `req.max_bytes == 0` with
///    [`WsError::RangeError`], bound the entire exchange (DNS, TCP, TLS, handshake,
///    sends, reads, and close) by `req.timeout_ms`, enforce cumulative inbound bytes
///    `<= req.max_bytes`, and inspect at most `req.max_frames` inbound data frames
///    when `req.match_json` is set.
/// 5. **Fuel accounting:** Record every inbound data frame byte via
///    [`WsProgress::record_inbound`] and every UTF-8 text frame inspected against
///    `req.match_json` via [`WsProgress::record_json_inspected`] on **both** `Ok`
///    and `Err` paths so post-effect fuel settlement charges all work performed.
/// 6. **Error scrubbing & fatality:** Never echo URLs, query strings, headers, or
///    peer close reasons into [`WsError`] messages. Return [`WsError::Internal`]
///    only for fatal host/configuration errors (never for catchable network/peer
///    failures), as the runtime treats `WsError::Internal` as a fatal host error.
#[async_trait::async_trait]
pub trait WsClient: Send + Sync {
    /// Execute one atomic WebSocket RPC exchange: connect, send `req.messages`,
    /// receive the first (or `req.match_json`-matching) reply frame, best-effort
    /// close, and update `progress` with inbound/JSON-inspected byte counts.
    async fn exchange(&self, req: &WsRequest, progress: &WsProgress) -> Result<WsOutcome, WsError>;
}

/// Strictly validate a raw WebSocket URL before parsing and canonicalize it.
///
/// Rejects missing explicit `ws://`/`wss://`, ASCII controls/whitespace/backslashes
/// or `@` in raw authority (blocking WHATWG special-scheme bypasses such as
/// `wss:@example.com/` and `wss:\@example.com/`), dot segments, fragments, port 0,
/// missing or dot-only hosts, multi-dot trailing anomalies, and URLs rejected by
/// `http::Uri`.
pub(crate) fn validate_ws_url(raw: &str) -> Result<Url, WsError> {
    let Some((scheme_raw, rest)) = raw.split_once("://") else {
        return Err(WsError::TypeError(
            "ws.exchange: url must start with ws:// or wss://".into(),
        ));
    };
    if !scheme_raw.eq_ignore_ascii_case("ws") && !scheme_raw.eq_ignore_ascii_case("wss") {
        return Err(WsError::TypeError(
            "ws.exchange: url scheme must be ws:// or wss://".into(),
        ));
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let raw_authority = &rest[..authority_end];
    if raw_authority.is_empty() {
        return Err(WsError::TypeError(
            "ws.exchange: url must include a host".into(),
        ));
    }
    for byte in raw_authority.bytes() {
        if byte <= 0x20 || byte == 0x7f || byte == b'\\' || byte == b'@' {
            return Err(WsError::TypeError(
                "ws.exchange: url authority contains disallowed characters or userinfo".into(),
            ));
        }
    }
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(WsError::TypeError(
            "ws.exchange: url must not contain control characters".into(),
        ));
    }
    refuse_dot_segments(raw).map_err(|refusal| {
        WsError::TypeError(format!(
            "ws.exchange: the URL path {:?} has the dot segment {:?}; build the path without dot segments",
            refusal.path, refusal.segment
        ))
    })?;

    let parsed = Url::parse(raw)
        .map_err(|_| WsError::TypeError("ws.exchange: invalid WebSocket URL".into()))?;
    if !matches!(parsed.scheme(), "ws" | "wss") {
        return Err(WsError::TypeError(
            "ws.exchange: url scheme must be ws:// or wss://".into(),
        ));
    }
    if parsed.fragment().is_some() {
        return Err(WsError::TypeError(
            "ws.exchange: url must not contain a fragment".into(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(WsError::TypeError(
            "ws.exchange: url must not contain userinfo".into(),
        ));
    }
    if parsed.port() == Some(0) {
        return Err(WsError::TypeError(
            "ws.exchange: url port must not be 0".into(),
        ));
    }
    match parsed.host() {
        None => {
            return Err(WsError::TypeError(
                "ws.exchange: url must include a host".into(),
            ));
        }
        Some(Host::Domain(domain)) => {
            let trimmed = domain.trim_end_matches('.');
            if trimmed.is_empty() || domain.starts_with('.') || domain.contains("..") {
                return Err(WsError::TypeError(
                    "ws.exchange: url host must not be empty or contain empty labels".into(),
                ));
            }
            if trimmed != host_without_trailing_dots(&parsed) {
                return Err(WsError::TypeError(
                    "ws.exchange: url host has malformed trailing dots".into(),
                ));
            }
        }
        Some(Host::Ipv4(_) | Host::Ipv6(_)) => {}
    }
    // Verify `http::Uri` accepts the canonicalized URL before entering effects or I/O.
    parsed
        .as_str()
        .parse::<http::Uri>()
        .map_err(|_| WsError::TypeError("ws.exchange: invalid WebSocket URI".into()))?;
    Ok(parsed)
}

/// Validate handshake headers: syntax, no case-insensitive duplicates, no reserved headers.
pub(crate) fn validate_headers(headers: &[(String, String)]) -> Result<(), WsError> {
    let mut seen = HashSet::with_capacity(headers.len());
    for (name, value) in headers {
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| WsError::TypeError("ws.exchange: invalid handshake header name".into()))?;
        let lower = header_name.as_str();
        if RESERVED_HEADERS.contains(&lower) {
            return Err(WsError::TypeError(format!(
                "ws.exchange: header '{lower}' is reserved for the WebSocket handshake"
            )));
        }
        if !seen.insert(lower.to_string()) {
            return Err(WsError::TypeError(format!(
                "ws.exchange: duplicate handshake header '{lower}'"
            )));
        }
        HeaderValue::from_str(value).map_err(|_| {
            WsError::TypeError(format!(
                "ws.exchange: invalid value for handshake header '{lower}'"
            ))
        })?;
    }
    Ok(())
}

/// Maximum byte length of one RFC 9110 subprotocol token.
pub(crate) const MAX_SUBPROTOCOL_BYTES: usize = 256;

/// Validate subprotocols: unique non-empty RFC 9110 `tchar` tokens, <= [`MAX_SUBPROTOCOL_BYTES`] bytes each.
pub(crate) fn validate_subprotocols(subprotocols: &[String]) -> Result<(), WsError> {
    let mut seen = HashSet::with_capacity(subprotocols.len());
    for token in subprotocols {
        if token.is_empty() || token.len() > MAX_SUBPROTOCOL_BYTES {
            return Err(WsError::RangeError(format!(
                "ws.exchange: subprotocol tokens must be 1–{MAX_SUBPROTOCOL_BYTES} bytes"
            )));
        }
        if !token.bytes().all(is_tchar) {
            return Err(WsError::TypeError(
                "ws.exchange: subprotocol must be a valid RFC 9110 token".into(),
            ));
        }
        if !seen.insert(token.as_str()) {
            return Err(WsError::TypeError(
                "ws.exchange: duplicate subprotocol in options.subprotocols".into(),
            ));
        }
    }
    Ok(())
}

/// RFC 9110 §5.6.2 `tchar`.
fn is_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn validate_json_path<'a>(path: &'a str, label: &str) -> Result<Vec<&'a str>, WsError> {
    if path.is_empty() {
        return Err(WsError::TypeError(format!(
            "ws.exchange: {label} JSON path must not be empty"
        )));
    }
    let segments: Vec<&str> = path.split('.').collect();
    if segments.len() > MAX_JSON_PATH_SEGMENTS {
        return Err(WsError::RangeError(format!(
            "ws.exchange: {label} JSON path exceeds maximum depth of {MAX_JSON_PATH_SEGMENTS}"
        )));
    }
    if segments.iter().any(|segment| segment.is_empty()) {
        return Err(WsError::TypeError(format!(
            "ws.exchange: {label} JSON path must not contain empty segments"
        )));
    }
    Ok(segments)
}

/// Validate follow-up steps: count, outbound message/byte bounds, `fromStep` range,
/// and `injectJson` paths and target JSON object syntax.
pub(crate) fn validate_follow_ups(
    initial_messages: &[WsFrame],
    follow_ups: &[WsFollowUp],
) -> Result<(), WsError> {
    if follow_ups.len() > MAX_FOLLOW_UPS {
        return Err(WsError::RangeError(format!(
            "ws.exchange: at most {MAX_FOLLOW_UPS} follow-up steps allowed (got {})",
            follow_ups.len()
        )));
    }
    let total_messages = initial_messages.len().saturating_add(follow_ups.len());
    if total_messages > MAX_OUTBOUND_MESSAGES {
        return Err(WsError::RangeError(format!(
            "ws.exchange: at most {MAX_OUTBOUND_MESSAGES} total outbound messages allowed (got {total_messages})"
        )));
    }
    let mut total_bytes: usize = initial_messages.iter().map(WsFrame::byte_len).sum();
    for (idx, step) in follow_ups.iter().enumerate() {
        let step_num = idx + 1;
        total_bytes = total_bytes.saturating_add(step.message.byte_len());
        if total_bytes > MAX_OUTBOUND_BYTES {
            return Err(WsError::RangeError(format!(
                "ws.exchange: outbound message payload exceeds limit of {MAX_OUTBOUND_BYTES} bytes"
            )));
        }
        if let Some(from) = step.from_step
            && (from as usize) >= step_num
        {
            return Err(WsError::RangeError(format!(
                "ws.exchange: followUps[{idx}].fromStep must reference an earlier step (0..{})",
                step_num - 1
            )));
        }
        if !step.inject_json.is_empty() {
            let WsFrame::Text(text) = &step.message else {
                return Err(WsError::TypeError(format!(
                    "ws.exchange: followUps[{idx}] with injectJson must use a JSON object text message"
                )));
            };
            let parsed: serde_json::Value = serde_json::from_str(text).map_err(|_| {
                WsError::TypeError(format!(
                    "ws.exchange: followUps[{idx}] with injectJson must use a valid JSON object message"
                ))
            })?;
            if !parsed.is_object() {
                return Err(WsError::TypeError(format!(
                    "ws.exchange: followUps[{idx}] with injectJson must use a JSON object message"
                )));
            }
            for (target_path, source_path) in &step.inject_json {
                validate_json_path(target_path, "injectJson target")?;
                validate_json_path(source_path, "injectJson source")?;
            }
        }
    }
    Ok(())
}

fn lookup_json_scalar<'a>(
    value: &'a serde_json::Value,
    segments: &[&str],
) -> Result<&'a serde_json::Value, WsError> {
    let mut current = value;
    for &segment in segments {
        let Some(next) = current.as_object().and_then(|obj| obj.get(segment)) else {
            return Err(WsError::Protocol(
                "ws.exchange: followUp injectJson source path not found in prior reply".into(),
            ));
        };
        current = next;
    }
    match current {
        serde_json::Value::String(s) => {
            if s.len() > MAX_INJECT_VALUE_BYTES {
                return Err(WsError::Protocol(format!(
                    "ws.exchange: followUp injectJson value exceeds limit of {MAX_INJECT_VALUE_BYTES} bytes"
                )));
            }
            Ok(current)
        }
        serde_json::Value::Number(_) | serde_json::Value::Bool(_) | serde_json::Value::Null => {
            Ok(current)
        }
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => Err(WsError::Protocol(
            "ws.exchange: followUp injectJson source path must resolve to a JSON scalar".into(),
        )),
    }
}

fn set_json_path(
    root: &mut serde_json::Value,
    segments: &[&str],
    inserted: serde_json::Value,
) -> Result<(), WsError> {
    let Some((last, parents)) = segments.split_last() else {
        return Err(WsError::TypeError(
            "ws.exchange: injectJson target JSON path must not be empty".into(),
        ));
    };
    let mut current = root;
    for &segment in parents {
        let Some(obj) = current.as_object_mut() else {
            return Err(WsError::Protocol(
                "ws.exchange: followUp injectJson target parent is not a JSON object".into(),
            ));
        };
        current = obj
            .entry(segment.to_string())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    }
    let Some(obj) = current.as_object_mut() else {
        return Err(WsError::Protocol(
            "ws.exchange: followUp injectJson target parent is not a JSON object".into(),
        ));
    };
    obj.insert((*last).to_string(), inserted);
    Ok(())
}

fn resolve_follow_up_frame(
    step: &WsFollowUp,
    step_num: usize,
    replies: &[WsReply],
    parsed_replies: &mut [Option<serde_json::Value>],
    progress: &WsProgress,
    remaining_outbound_bytes: usize,
) -> Result<WsFrame, WsError> {
    if step.inject_json.is_empty() {
        return Ok(step.message.clone());
    }
    let source_idx = step.from_step.map_or(step_num - 1, |idx| idx as usize);
    let Some(source_reply) = replies.get(source_idx) else {
        return Err(WsError::Protocol(
            "ws.exchange: followUp fromStep references unavailable reply".into(),
        ));
    };
    if parsed_replies[source_idx].is_none() {
        if source_reply.kind != WsFrameKind::Text {
            return Err(WsError::Protocol(
                "ws.exchange: followUp injectJson requires a UTF-8 JSON text reply".into(),
            ));
        }
        let text = std::str::from_utf8(&source_reply.payload).map_err(|_| {
            WsError::Protocol("ws.exchange: prior reply was not valid UTF-8".into())
        })?;
        progress.record_json_inspected(source_reply.payload.len() as u64);
        let parsed: serde_json::Value = serde_json::from_str(text).map_err(|_| {
            WsError::Protocol(
                "ws.exchange: followUp injectJson prior reply was not valid JSON".into(),
            )
        })?;
        parsed_replies[source_idx] = Some(parsed);
    }
    let Some(source_json) = parsed_replies[source_idx].as_ref() else {
        return Err(WsError::Internal("parsed reply cache missing".into()));
    };

    let WsFrame::Text(template) = &step.message else {
        return Err(WsError::TypeError(
            "ws.exchange: followUp with injectJson must use a JSON object text message".into(),
        ));
    };
    let mut target_json: serde_json::Value = serde_json::from_str(template).map_err(|_| {
        WsError::TypeError(
            "ws.exchange: followUp with injectJson must use a valid JSON object message".into(),
        )
    })?;
    if !target_json.is_object() {
        return Err(WsError::TypeError(
            "ws.exchange: followUp with injectJson must use a JSON object message".into(),
        ));
    }

    for (target_path, source_path) in &step.inject_json {
        let source_segments = validate_json_path(source_path, "injectJson source")?;
        let target_segments = validate_json_path(target_path, "injectJson target")?;
        let scalar = lookup_json_scalar(source_json, &source_segments)?.clone();
        set_json_path(&mut target_json, &target_segments, scalar)?;
    }

    let serialized = serde_json::to_string(&target_json)
        .map_err(|_| WsError::Internal("failed to serialize follow-up JSON message".into()))?;
    if serialized.len() > remaining_outbound_bytes {
        return Err(WsError::RangeError(format!(
            "ws.exchange: outbound message payload exceeds limit of {MAX_OUTBOUND_BYTES} bytes"
        )));
    }
    Ok(WsFrame::Text(serialized))
}

static DEFAULT_TLS_CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();

fn default_tls_config() -> Result<Arc<rustls::ClientConfig>, WsError> {
    DEFAULT_TLS_CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
            Ok(Arc::new(config))
        })
        .clone()
        .map_err(WsError::Internal)
}

/// Default [`WsClient`] backed by `tokio-tungstenite` + `tokio-rustls`, enforcing
/// [`NetworkPolicy`] DNS pinning and [`HttpTransportPolicy`] scheme checks.
pub struct TungsteniteWsClient {
    policy: Arc<NetworkPolicy>,
    #[cfg(test)]
    allow_insecure_ws_for_test: bool,
    #[cfg(test)]
    custom_tls_config: Option<Arc<rustls::ClientConfig>>,
}

impl TungsteniteWsClient {
    pub fn new(policy: Arc<NetworkPolicy>) -> Self {
        Self {
            policy,
            #[cfg(test)]
            allow_insecure_ws_for_test: false,
            #[cfg(test)]
            custom_tls_config: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn allow_insecure_ws(mut self) -> Self {
        self.allow_insecure_ws_for_test = true;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_tls_config(mut self, config: Arc<rustls::ClientConfig>) -> Self {
        self.custom_tls_config = Some(config);
        self
    }

    fn tls_config(&self) -> Result<Arc<rustls::ClientConfig>, WsError> {
        #[cfg(test)]
        if let Some(config) = &self.custom_tls_config {
            return Ok(Arc::clone(config));
        }
        default_tls_config()
    }

    fn check_scheme_policy(
        &self,
        url: &Url,
        transport_policy: Option<&HttpTransportPolicy>,
    ) -> Result<(), WsError> {
        if let Some(policy) = transport_policy {
            return policy.check_ws_destination(url).map_err(WsError::Policy);
        }
        if url.scheme() == "wss" {
            return Ok(());
        }
        #[cfg(test)]
        if self.allow_insecure_ws_for_test {
            return Ok(());
        }
        Err(WsError::Policy(TransportPolicyError::BlueprintRequiresWss))
    }

    async fn resolve_addrs(
        &self,
        url: &Url,
        deadline: &Deadline,
    ) -> Result<Vec<SocketAddr>, WsError> {
        let port = url
            .port_or_known_default()
            .ok_or_else(|| WsError::TypeError("ws.exchange: URL has no port".into()))?;
        self.policy
            .check_literal_host(url.as_str())
            .map_err(WsError::EgressDenied)?;
        match url.host() {
            Some(Host::Ipv4(ip)) => Ok(vec![SocketAddr::new(IpAddr::V4(ip), port)]),
            Some(Host::Ipv6(ip)) => Ok(vec![SocketAddr::new(IpAddr::V6(ip), port)]),
            Some(Host::Domain(domain)) => {
                let remaining = deadline.remaining_duration().ok_or(WsError::Timeout)?;
                let resolved =
                    tokio::time::timeout(remaining, self.policy.resolve_permitted(domain))
                        .await
                        .map_err(|_| WsError::Timeout)?
                        .map_err(|failure| match failure {
                            ResolveFailure::Blocked(msg) => WsError::EgressDenied(msg),
                            ResolveFailure::Lookup(_) => {
                                WsError::Network("DNS resolution failed".into())
                            }
                        })?;
                let addrs: Vec<SocketAddr> = resolved
                    .into_iter()
                    .map(|addr| SocketAddr::new(addr.ip(), port))
                    .collect();
                Ok(interleave_address_families(addrs))
            }
            None => Err(WsError::TypeError(
                "ws.exchange: url must include a host".into(),
            )),
        }
    }

    async fn connect_tcp(
        &self,
        addrs: &[SocketAddr],
        deadline: &Deadline,
    ) -> Result<TcpStream, WsError> {
        if addrs.is_empty() {
            return Err(WsError::Network("no addresses available to connect".into()));
        }
        let multi = addrs.len() > 1;
        let mut saw_timeout = false;
        for &addr in addrs {
            let remaining = deadline.remaining_duration().ok_or(WsError::Timeout)?;
            let slice = if multi {
                remaining.min(PER_ADDR_CONNECT_CAP)
            } else {
                remaining
            };
            match tokio::time::timeout(slice, TcpStream::connect(addr)).await {
                Ok(Ok(stream)) => {
                    let _ = stream.set_nodelay(true);
                    return Ok(stream);
                }
                Ok(Err(_)) => continue,
                Err(_) => {
                    saw_timeout = true;
                    if deadline.remaining_duration().is_none() {
                        return Err(WsError::Timeout);
                    }
                }
            }
        }
        if saw_timeout {
            Err(WsError::Timeout)
        } else {
            Err(WsError::Network("TCP connection failed".into()))
        }
    }
}

/// Interleave IPv4 and IPv6 addresses so a blackholed address family cannot
/// consume the entire connect deadline ahead of the other family.
fn interleave_address_families(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for addr in addrs {
        if addr.is_ipv4() {
            v4.push(addr);
        } else {
            v6.push(addr);
        }
    }
    let mut out = Vec::with_capacity(v4.len() + v6.len());
    let mut i4 = v4.into_iter();
    let mut i6 = v6.into_iter();
    loop {
        match (i4.next(), i6.next()) {
            (Some(a), Some(b)) => {
                out.push(a);
                out.push(b);
            }
            (Some(a), None) => out.push(a),
            (None, Some(b)) => out.push(b),
            (None, None) => break,
        }
    }
    out
}

fn server_name_for(url: &Url) -> Result<ServerName<'static>, WsError> {
    match url.host() {
        Some(Host::Ipv4(ip)) => Ok(ServerName::from(IpAddr::V4(ip))),
        Some(Host::Ipv6(ip)) => Ok(ServerName::from(IpAddr::V6(ip))),
        Some(Host::Domain(_)) => {
            let normalized = host_without_trailing_dots(url).to_string();
            ServerName::try_from(normalized)
                .map_err(|_| WsError::TypeError("ws.exchange: invalid TLS server name".into()))
        }
        None => Err(WsError::TypeError(
            "ws.exchange: url must include a host".into(),
        )),
    }
}

fn normalized_host_header(url: &Url) -> Result<HeaderValue, WsError> {
    let host_part = match url.host() {
        Some(Host::Ipv6(ip)) => format!("[{ip}]"),
        Some(Host::Ipv4(ip)) => ip.to_string(),
        Some(Host::Domain(_)) => host_without_trailing_dots(url).to_string(),
        None => {
            return Err(WsError::TypeError(
                "ws.exchange: url must include a host".into(),
            ));
        }
    };
    let default_port = if url.scheme() == "wss" { 443 } else { 80 };
    let header_text = match url.port() {
        Some(port) if port != default_port => format!("{host_part}:{port}"),
        _ => host_part,
    };
    HeaderValue::from_str(&header_text)
        .map_err(|_| WsError::TypeError("ws.exchange: invalid Host header".into()))
}

fn build_client_request(
    url: &Url,
    headers: &[(String, String)],
    subprotocols: &[String],
) -> Result<http::Request<()>, WsError> {
    let mut client_req = url
        .as_str()
        .into_client_request()
        .map_err(|_| WsError::TypeError("ws.exchange: invalid WebSocket request URI".into()))?;
    client_req
        .headers_mut()
        .insert(http::header::HOST, normalized_host_header(url)?);
    for (name, value) in headers {
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| WsError::TypeError("ws.exchange: invalid handshake header name".into()))?;
        let header_value = HeaderValue::from_str(value).map_err(|_| {
            WsError::TypeError("ws.exchange: invalid handshake header value".into())
        })?;
        client_req.headers_mut().append(header_name, header_value);
    }
    if !subprotocols.is_empty() {
        let joined = subprotocols.join(", ");
        let header_value = HeaderValue::from_str(&joined).map_err(|_| {
            WsError::TypeError("ws.exchange: invalid Sec-WebSocket-Protocol header".into())
        })?;
        client_req
            .headers_mut()
            .insert(http::header::SEC_WEBSOCKET_PROTOCOL, header_value);
    }
    Ok(client_req)
}

/// Validate RFC 6455 §4.1 server upgrade headers (`Sec-WebSocket-Extensions` and
/// `Sec-WebSocket-Protocol`) using `get_all`.
fn validate_handshake_response(
    response: &tungstenite::handshake::client::Response,
    offered_subprotocols: &[String],
) -> Result<Option<String>, WsError> {
    if response
        .headers()
        .get_all("sec-websocket-extensions")
        .iter()
        .next()
        .is_some()
    {
        return Err(WsError::Protocol(
            "WebSocket server negotiated unsolicited Sec-WebSocket-Extensions".into(),
        ));
    }

    let proto_values: Vec<&HeaderValue> = response
        .headers()
        .get_all(http::header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .collect();
    if offered_subprotocols.is_empty() {
        if !proto_values.is_empty() {
            return Err(WsError::Protocol(
                "WebSocket server returned unsolicited Sec-WebSocket-Protocol".into(),
            ));
        }
        return Ok(None);
    }
    let [proto] = proto_values.as_slice() else {
        return Err(WsError::Protocol(
            "WebSocket server returned invalid Sec-WebSocket-Protocol header count".into(),
        ));
    };
    let negotiated = proto.to_str().map_err(|_| {
        WsError::Protocol("WebSocket server returned non-ASCII Sec-WebSocket-Protocol".into())
    })?;
    if !offered_subprotocols
        .iter()
        .any(|offered| offered == negotiated)
    {
        return Err(WsError::Protocol(
            "WebSocket server selected an unoffered Sec-WebSocket-Protocol".into(),
        ));
    }
    Ok(Some(negotiated.to_string()))
}

fn map_tungstenite_error(error: tungstenite::Error, max_bytes: u64) -> WsError {
    match error {
        tungstenite::Error::Http(response) => WsError::HandshakeStatus(response.status().as_u16()),
        tungstenite::Error::Capacity(CapacityError::MessageTooLong { .. }) => {
            WsError::TooLarge { limit: max_bytes }
        }
        tungstenite::Error::Capacity(CapacityError::TooManyHeaders) => {
            WsError::Protocol("WebSocket handshake returned too many headers".into())
        }
        tungstenite::Error::AttackAttempt => {
            WsError::Protocol("WebSocket handshake response exceeded safety bounds".into())
        }
        tungstenite::Error::Protocol(_) => WsError::Protocol("WebSocket protocol error".into()),
        tungstenite::Error::Utf8(_) => {
            WsError::Protocol("WebSocket text frame was not valid UTF-8".into())
        }
        tungstenite::Error::Url(_) | tungstenite::Error::HttpFormat(_) => {
            WsError::TypeError("ws.exchange: invalid WebSocket request".into())
        }
        tungstenite::Error::AlreadyClosed | tungstenite::Error::ConnectionClosed => {
            WsError::ClosedBeforeReply { code: None }
        }
        tungstenite::Error::Io(_) => WsError::Network("WebSocket I/O error".into()),
        tungstenite::Error::Tls(_) => WsError::Network("WebSocket TLS error".into()),
        tungstenite::Error::WriteBufferFull(_) => {
            WsError::Network("WebSocket write buffer full".into())
        }
    }
}

async fn with_deadline<F, T>(deadline: &Deadline, fut: F) -> Result<T, WsError>
where
    F: std::future::Future<Output = T>,
{
    let remaining = deadline.remaining_duration().ok_or(WsError::Timeout)?;
    tokio::time::timeout(remaining, fut)
        .await
        .map_err(|_| WsError::Timeout)
}

async fn send_messages<S>(
    ws: &mut tokio_tungstenite::WebSocketStream<S>,
    messages: &[WsFrame],
    deadline: &Deadline,
    max_bytes: u64,
) -> Result<(), WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    for message in messages {
        let frame = match message {
            WsFrame::Text(text) => Message::Text(Utf8Bytes::from(text.as_str())),
            WsFrame::Binary(bytes) => Message::Binary(bytes.clone().into()),
        };
        with_deadline(deadline, ws.feed(frame))
            .await?
            .map_err(|err| map_tungstenite_error(err, max_bytes))?;
    }
    if !messages.is_empty() {
        with_deadline(deadline, ws.flush())
            .await?
            .map_err(|err| map_tungstenite_error(err, max_bytes))?;
    }
    Ok(())
}

#[derive(Default)]
struct RecvBudget {
    total_inbound: u64,
    total_skipped: u32,
    control_frames: u32,
}

async fn receive_reply<S>(
    ws: &mut tokio_tungstenite::WebSocketStream<S>,
    matcher: Option<&BTreeMap<String, MatchScalar>>,
    max_bytes: u64,
    max_frames: u32,
    budget: &mut RecvBudget,
    deadline: &Deadline,
    progress: &WsProgress,
) -> Result<(WsReply, Option<serde_json::Value>), WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut step_skipped: u32 = 0;

    loop {
        let Some(frame) = with_deadline(deadline, ws.next()).await? else {
            return Err(WsError::ClosedBeforeReply { code: None });
        };
        let frame = frame.map_err(|err| map_tungstenite_error(err, max_bytes))?;
        match frame {
            Message::Ping(_) => {
                budget.control_frames = budget.control_frames.saturating_add(1);
                if budget.control_frames > MAX_CONTROL_FRAMES {
                    return Err(WsError::Protocol(
                        "WebSocket peer exceeded control-frame limit".into(),
                    ));
                }
                // `tungstenite` automatically queues the matching Pong on Ping read;
                // flush it under the shared deadline without sending a duplicate Pong.
                with_deadline(deadline, ws.flush())
                    .await?
                    .map_err(|err| map_tungstenite_error(err, max_bytes))?;
            }
            Message::Pong(_) => {
                budget.control_frames = budget.control_frames.saturating_add(1);
                if budget.control_frames > MAX_CONTROL_FRAMES {
                    return Err(WsError::Protocol(
                        "WebSocket peer exceeded control-frame limit".into(),
                    ));
                }
            }
            Message::Close(close) => {
                let code = close.map(|c| u16::from(c.code));
                return Err(WsError::ClosedBeforeReply { code });
            }
            Message::Frame(_) => {}
            Message::Text(text) => {
                let len = text.len() as u64;
                progress.record_inbound(len);
                budget.total_inbound = budget.total_inbound.saturating_add(len);
                if budget.total_inbound > max_bytes {
                    return Err(WsError::TooLarge { limit: max_bytes });
                }
                match matcher {
                    None => {
                        return Ok((
                            WsReply {
                                kind: WsFrameKind::Text,
                                payload: text.as_bytes().to_vec(),
                                skipped_frames: step_skipped,
                            },
                            None,
                        ));
                    }
                    Some(matcher) => {
                        progress.record_json_inspected(len);
                        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text.as_str())
                            && matches_json_object(matcher, &parsed)
                        {
                            return Ok((
                                WsReply {
                                    kind: WsFrameKind::Text,
                                    payload: text.as_bytes().to_vec(),
                                    skipped_frames: step_skipped,
                                },
                                Some(parsed),
                            ));
                        }
                        step_skipped = step_skipped.saturating_add(1);
                        budget.total_skipped = budget.total_skipped.saturating_add(1);
                        if budget.total_skipped >= max_frames {
                            return Err(WsError::NoMatchingFrame {
                                skipped: budget.total_skipped,
                            });
                        }
                    }
                }
            }
            Message::Binary(bytes) => {
                let len = bytes.len() as u64;
                progress.record_inbound(len);
                budget.total_inbound = budget.total_inbound.saturating_add(len);
                if budget.total_inbound > max_bytes {
                    return Err(WsError::TooLarge { limit: max_bytes });
                }
                if matcher.is_none() {
                    return Ok((
                        WsReply {
                            kind: WsFrameKind::Binary,
                            payload: bytes.to_vec(),
                            skipped_frames: step_skipped,
                        },
                        None,
                    ));
                }
                step_skipped = step_skipped.saturating_add(1);
                budget.total_skipped = budget.total_skipped.saturating_add(1);
                if budget.total_skipped >= max_frames {
                    return Err(WsError::NoMatchingFrame {
                        skipped: budget.total_skipped,
                    });
                }
            }
        }
    }
}

async fn send_graceful_close<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>, deadline: &Deadline)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    // Best-effort graceful close: ignore errors or peer drops so the matched reply is never lost.
    if let Some(remaining) = deadline.remaining_duration() {
        let close_budget = remaining.min(CLOSE_FLUSH_CAP);
        let close_frame = CloseFrame {
            code: CloseCode::Normal,
            reason: Utf8Bytes::default(),
        };
        let _ =
            tokio::time::timeout(close_budget, ws.send(Message::Close(Some(close_frame)))).await;
    }
}

async fn run_ws_session<S>(
    stream: S,
    client_req: http::Request<()>,
    req: &WsRequest,
    deadline: &Deadline,
    progress: &WsProgress,
) -> Result<WsOutcome, WsError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let max_bytes_usize = usize::try_from(req.max_bytes).unwrap_or(usize::MAX);
    let config = WebSocketConfig::default()
        .max_message_size(Some(max_bytes_usize))
        .max_frame_size(Some(max_bytes_usize))
        .accept_unmasked_frames(false);

    let (mut ws, response) = with_deadline(
        deadline,
        tokio_tungstenite::client_async_with_config(client_req, stream, Some(config)),
    )
    .await?
    .map_err(|err| map_tungstenite_error(err, req.max_bytes))?;

    let subprotocol = validate_handshake_response(&response, &req.subprotocols)?;
    let mut budget = RecvBudget::default();

    send_messages(&mut ws, &req.messages, deadline, req.max_bytes).await?;
    let (reply0, parsed0) = receive_reply(
        &mut ws,
        req.match_json.as_ref(),
        req.max_bytes,
        req.max_frames,
        &mut budget,
        deadline,
        progress,
    )
    .await?;

    if req.follow_ups.is_empty() {
        send_graceful_close(&mut ws, deadline).await;
        return Ok(WsOutcome {
            kind: reply0.kind,
            payload: reply0.payload,
            subprotocol,
            skipped_frames: reply0.skipped_frames,
            replies: Vec::new(),
        });
    }

    let total_steps = 1 + req.follow_ups.len();
    let mut replies = Vec::with_capacity(total_steps);
    let mut parsed_replies = Vec::with_capacity(total_steps);
    replies.push(reply0);
    parsed_replies.push(parsed0);

    let mut sent_bytes: usize = req.messages.iter().map(WsFrame::byte_len).sum();
    for (idx, step) in req.follow_ups.iter().enumerate() {
        let step_num = idx + 1;
        let remaining_out = MAX_OUTBOUND_BYTES.saturating_sub(sent_bytes);
        let frame = resolve_follow_up_frame(
            step,
            step_num,
            &replies,
            &mut parsed_replies,
            progress,
            remaining_out,
        )?;
        sent_bytes = sent_bytes.saturating_add(frame.byte_len());
        send_messages(&mut ws, &[frame], deadline, req.max_bytes).await?;
        let (reply, parsed) = receive_reply(
            &mut ws,
            step.match_json.as_ref(),
            req.max_bytes,
            req.max_frames,
            &mut budget,
            deadline,
            progress,
        )
        .await?;
        replies.push(reply);
        parsed_replies.push(parsed);
    }

    send_graceful_close(&mut ws, deadline).await;

    let last = replies
        .last()
        .ok_or_else(|| WsError::Internal("multi-step exchange produced no replies".into()))?;
    Ok(WsOutcome {
        kind: last.kind,
        payload: last.payload.clone(),
        subprotocol,
        skipped_frames: budget.total_skipped,
        replies,
    })
}

#[async_trait::async_trait]
impl WsClient for TungsteniteWsClient {
    async fn exchange(&self, req: &WsRequest, progress: &WsProgress) -> Result<WsOutcome, WsError> {
        if req.timeout_ms == 0 {
            return Err(WsError::RangeError(
                "ws.exchange: timeoutMs must be at least 1 ms".into(),
            ));
        }
        if req.max_bytes == 0 {
            return Err(WsError::RangeError(
                "ws.exchange: maxBytes must be at least 1 byte".into(),
            ));
        }
        let url = validate_ws_url(&req.url)?;
        self.check_scheme_policy(&url, req.transport_policy.as_deref())?;
        validate_headers(&req.headers)?;
        validate_subprotocols(&req.subprotocols)?;
        validate_follow_ups(&req.messages, &req.follow_ups)?;

        let deadline = Deadline::new(req.timeout_ms);
        let addrs = self.resolve_addrs(&url, &deadline).await?;
        let tcp = self.connect_tcp(&addrs, &deadline).await?;
        let client_req = build_client_request(&url, &req.headers, &req.subprotocols)?;

        if url.scheme() == "wss" {
            let tls_config = self.tls_config()?;
            let server_name = server_name_for(&url)?;
            let connector = TlsConnector::from(tls_config);
            let tls_stream = with_deadline(&deadline, connector.connect(server_name, tcp))
                .await?
                .map_err(|_| WsError::Network("WebSocket TLS handshake failed".into()))?;
            run_ws_session(tls_stream, client_req, req, &deadline, progress).await
        } else {
            run_ws_session(tcp, client_req, req, &deadline, progress).await
        }
    }
}
