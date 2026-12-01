//! `submilli:ws` — single-shot durable WebSocket RPC.
//!
//! One async host function (`exchange`) registered under `submilli:ws`: connects,
//! sends 0–16 frames, waits for the first (or `matchJson`-matching) reply frame,
//! closes cleanly, and records the exchange atomically in `EffectHistory`.

pub(crate) mod declaration;
pub mod transport;

use std::collections::BTreeMap;
use std::sync::Arc;

use wasmtime::{Caller, FuncType, HeapType, Linker, RefType, Val, ValType};

use crate::runtime::StoreData;
use crate::runtime::array_storage::ArrayStorage;
use crate::runtime::call_log::{Payload, Side, mask_headers, mask_url, record_payload};
use crate::runtime::effects;
use crate::runtime::fuel;
use crate::runtime::host::{
    abi_arg, fatal_host_error, range_error, read_boxed_number, read_string_arg,
    read_uint8_array_arg, register_host_value_async, string_code_unit_len, timeout_error,
    type_error, uint8_array_len, write_boxed_number_struct, write_submilli_string_struct,
    write_submilli_uint8array_struct,
};
use crate::runtime::intrinsic_types::{build_intrinsic_types, intrinsic_types};
use crate::runtime::prelude::collection::is_a;
use crate::runtime::prelude::map;
use crate::runtime::prelude::object::{self, PlainScalar};
use crate::stdlib::abi;
use crate::stdlib::http::{NetworkPolicy, host_and_path, present_field};
use crate::stdlib::shared::{
    PrincipalError, audit_denial_in, check_and_approve_call, running_package,
};

pub const MODULE_NAME: &str = "submilli:ws";

pub use declaration::package_declaration;
pub use transport::{
    MatchScalar, TungsteniteWsClient, WsClient, WsError, WsFollowUp, WsFrame, WsFrameKind,
    WsOutcome, WsProgress, WsReply, WsRequest,
};

const MAX_URL_BYTES: usize = 8 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const DEFAULT_MAX_BYTES: u64 = 1_048_576;
const DEFAULT_MAX_FRAMES: u32 = 64;
const MAX_FRAMES_CEILING: u32 = 1_024;
const MAX_OUTBOUND_MESSAGES: usize = transport::MAX_OUTBOUND_MESSAGES;
const MAX_OUTBOUND_BYTES: usize = transport::MAX_OUTBOUND_BYTES;
const MAX_FOLLOW_UPS: usize = transport::MAX_FOLLOW_UPS;
const MAX_HEADERS: usize = 64;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_SUBPROTOCOLS: usize = 16;
const MAX_MATCH_JSON_ENTRIES: usize = 16;
const MAX_MATCH_JSON_BYTES: usize = 4_096;
const MAX_INJECT_JSON_ENTRIES: usize = 16;
const MAX_INJECT_JSON_BYTES: usize = 4_096;

pub fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let intr = build_intrinsic_types(&engine)?;
    let string = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intr.string.clone()),
    ));
    let object = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));
    let nullable_object = ValType::Ref(RefType::new(true, HeapType::ConcreteStruct(intr.object)));

    // exchange(url: string, messages: Message | Message[], options?: ExchangeOptions) -> ExchangeResult
    register_host_value_async(
        linker,
        MODULE_NAME,
        crate::mangle::package_symbol(MODULE_NAME, "exchange"),
        FuncType::new(
            &engine,
            [string, object, nullable_object.clone()],
            [nullable_object],
        ),
        |caller, params| Box::pin(async move { perform_exchange(caller, params).await }),
    )?;
    Ok(())
}

struct ExchangeOptions {
    headers: Vec<(String, String)>,
    subprotocols: Vec<String>,
    match_json: Option<BTreeMap<String, MatchScalar>>,
    follow_ups: Vec<WsFollowUp>,
    timeout_ms: u64,
    max_bytes: u64,
    max_frames: u32,
}

async fn perform_exchange(
    caller: &mut Caller<'_, StoreData>,
    params: &[Val],
) -> wasmtime::Result<Val> {
    let url_val = abi_arg(params, 0)?;
    let url_units = string_code_unit_len(&mut *caller, url_val, "ws.exchange (url)")?;
    if url_units > MAX_URL_BYTES {
        return Err(range_error(format!(
            "ws.exchange: url exceeds limit of {MAX_URL_BYTES} bytes"
        )));
    }
    let raw_url = read_string_arg(&mut *caller, url_val, "ws.exchange (url)")?;
    if raw_url.len() > MAX_URL_BYTES {
        return Err(range_error(format!(
            "ws.exchange: url exceeds limit of {MAX_URL_BYTES} bytes"
        )));
    }
    // Validate URL strictly before reading messages or options so rejected URLs do no extra work.
    let parsed_url = transport::validate_ws_url(&raw_url).map_err(ws_error_to_wasmtime)?;
    let protocol = parsed_url.scheme().to_string();
    let (host_str, path_str) = host_and_path(&parsed_url);
    let url = parsed_url.to_string();

    let messages = read_messages(caller, abi_arg(params, 1)?)?;
    let options = read_options(caller, abi_arg(params, 2)?)?;

    transport::validate_headers(&options.headers).map_err(ws_error_to_wasmtime)?;
    transport::validate_subprotocols(&options.subprotocols).map_err(ws_error_to_wasmtime)?;
    transport::validate_follow_ups(&messages, &options.follow_ups).map_err(ws_error_to_wasmtime)?;

    let message_count = (messages.len() + options.follow_ups.len()) as u64;
    let payload_bytes: u64 = messages
        .iter()
        .map(|m| m.byte_len() as u64)
        .chain(
            options
                .follow_ups
                .iter()
                .map(|s| s.message.byte_len() as u64),
        )
        .sum();
    let cap_context = serde_json::json!({
        "host": host_str,
        "path": path_str,
        "protocol": protocol,
        "message_count": message_count,
        "payload_bytes": payload_bytes,
        "timeout_ms": options.timeout_ms,
    });
    let ticket = check_and_approve_call(&mut *caller, "ws.exchange", cap_context.clone()).await?;

    record_payload(&*caller, ticket, Side::Request, || {
        request_payload(
            &url,
            &options.headers,
            options.subprotocols.len(),
            message_count,
            payload_bytes,
            options.timeout_ms,
        )
    });

    // Deterministic pre-effect IO fuel across both live and replay runs.
    let outbound_bytes = outbound_io_bytes(
        &url,
        &options.headers,
        &options.subprotocols,
        &messages,
        &options.follow_ups,
    );
    fuel::charge(&mut *caller, fuel::IO, outbound_bytes)?;

    let request = WsRequest {
        url,
        headers: options.headers,
        subprotocols: options.subprotocols,
        messages,
        match_json: options.match_json,
        follow_ups: options.follow_ups,
        timeout_ms: options.timeout_ms,
        max_bytes: options.max_bytes,
        max_frames: options.max_frames,
        transport_policy: None,
    };

    let outcome = effects::execute(caller, "ws.exchange", request, move |caller, _, mut req| {
        Box::pin(async move {
            req.transport_policy = caller.data().auth_proxy.transport_policy();
            let client: Arc<dyn WsClient> = if let Some(client) = &caller.data().ws_client {
                Arc::clone(client)
            } else {
                let policy = caller
                    .data()
                    .http_client
                    .network_policy()
                    .unwrap_or_else(|| Arc::new(NetworkPolicy::deny_private()));
                Arc::new(TungsteniteWsClient::new(policy))
            };
            let progress = WsProgress::default();
            let result = client.exchange(&req, &progress).await;

            // Load-bearing for `submilli-server` egress audit records.
            if matches!(result, Err(WsError::EgressDenied(_))) {
                let caller_pkg = running_package(caller).or_else(PrincipalError::label_or_error)?;
                audit_denial_in(
                    caller,
                    ticket,
                    &caller_pkg,
                    "ws.exchange",
                    &cap_context,
                    "egress_guard",
                    "outbound destination refused",
                );
            }

            record_payload(&*caller, ticket, Side::Response, || {
                response_payload(&result)
            });

            // Settle inbound network & JSON-matching fuel on both Ok and Err outcomes.
            fuel::settle(&mut *caller, fuel::IO, progress.inbound_bytes())?;
            fuel::settle(&mut *caller, fuel::PARSE, progress.json_inspected_bytes())?;

            result.map_err(ws_error_to_wasmtime)
        })
    })
    .await?;

    fuel::settle_result(caller, |caller| write_exchange_result(caller, outcome))
}

fn read_messages(caller: &mut Caller<'_, StoreData>, val: &Val) -> wasmtime::Result<Vec<WsFrame>> {
    let intr = intrinsic_types(&mut *caller)?;
    if is_a(caller, val, &intr.array)? {
        let storage = ArrayStorage::read(caller, val)?;
        if storage.len as usize > MAX_OUTBOUND_MESSAGES {
            return Err(range_error(format!(
                "ws.exchange: at most {MAX_OUTBOUND_MESSAGES} outbound messages allowed (got {})",
                storage.len
            )));
        }
        let elems = storage.snapshot(caller)?;
        let mut out = Vec::with_capacity(elems.len());
        let mut total_bytes: usize = 0;
        for elem in &elems {
            let remaining = MAX_OUTBOUND_BYTES.saturating_sub(total_bytes);
            let frame = read_single_message(caller, elem, remaining)?;
            total_bytes = total_bytes.saturating_add(frame.byte_len());
            out.push(frame);
        }
        return Ok(out);
    }
    let frame = read_single_message(caller, val, MAX_OUTBOUND_BYTES)?;
    Ok(vec![frame])
}

fn read_single_message(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    remaining_bytes: usize,
) -> wasmtime::Result<WsFrame> {
    let intr = intrinsic_types(&mut *caller)?;
    if is_a(caller, val, &intr.string)? {
        let units = string_code_unit_len(caller, val, "ws.exchange (messages)")?;
        if units > remaining_bytes {
            return Err(range_error(format!(
                "ws.exchange: outbound message payload exceeds limit of {MAX_OUTBOUND_BYTES} bytes"
            )));
        }
        let text = read_string_arg(caller, val, "ws.exchange (messages)")?;
        if text.len() > remaining_bytes {
            return Err(range_error(format!(
                "ws.exchange: outbound message payload exceeds limit of {MAX_OUTBOUND_BYTES} bytes"
            )));
        }
        return Ok(WsFrame::Text(text));
    }
    if is_a(caller, val, &intr.uint8_array)? {
        let len = uint8_array_len(caller, val, "ws.exchange (messages)")?;
        if len > remaining_bytes {
            return Err(range_error(format!(
                "ws.exchange: outbound message payload exceeds limit of {MAX_OUTBOUND_BYTES} bytes"
            )));
        }
        let bytes = read_uint8_array_arg(caller, val, "ws.exchange (messages)")?;
        return Ok(WsFrame::Binary(bytes));
    }
    Err(type_error(
        "ws.exchange: each message must be a string or Uint8Array",
    ))
}

fn read_options(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<ExchangeOptions> {
    let max_bytes_ceiling = caller.data().ws_max_response_size;
    if max_bytes_ceiling == 0 {
        return Err(fatal_host_error(
            "ws.exchange: response size cap must be at least 1 byte",
        ));
    }
    let max_timeout_ceiling = caller.data().ws_max_timeout_ms;
    if max_timeout_ceiling == 0 {
        return Err(fatal_host_error(
            "ws.exchange: timeout cap must be at least 1 ms",
        ));
    }
    let mut options = ExchangeOptions {
        headers: Vec::new(),
        subprotocols: Vec::new(),
        match_json: None,
        follow_ups: Vec::new(),
        timeout_ms: DEFAULT_TIMEOUT_MS.min(max_timeout_ceiling),
        max_bytes: DEFAULT_MAX_BYTES.min(max_bytes_ceiling),
        max_frames: DEFAULT_MAX_FRAMES,
    };
    if crate::runtime::prelude::undefined::is_undefined(caller, val)? {
        return Ok(options);
    }
    let intr = intrinsic_types(&mut *caller)?;
    if !is_a(caller, val, &intr.object_shape)? {
        return Err(type_error(
            "ws.exchange: options must be an object or undefined",
        ));
    }

    if let Some(v) = present_field(caller, val, "headers")? {
        options.headers = map::bounded_string_entries(
            caller,
            &v,
            MAX_HEADERS,
            MAX_HEADER_BYTES,
            "ws.exchange (headers)",
        )?;
    }
    if let Some(v) = present_field(caller, val, "subprotocols")? {
        options.subprotocols = read_subprotocols(caller, &v)?;
    }
    if let Some(v) = present_field(caller, val, "matchJson")? {
        options.match_json = Some(read_match_json(caller, &v)?);
    }
    if let Some(v) = present_field(caller, val, "followUps")? {
        options.follow_ups = read_follow_ups(caller, &v)?;
    }
    if let Some(v) = present_field(caller, val, "timeoutMs")? {
        let n = read_number_option(caller, &v, &intr.boxed_number, "timeoutMs")?;
        options.timeout_ms = bounded_u64(n, 1, max_timeout_ceiling, "timeoutMs")?;
    }
    if let Some(v) = present_field(caller, val, "maxBytes")? {
        let n = read_number_option(caller, &v, &intr.boxed_number, "maxBytes")?;
        options.max_bytes = bounded_u64(n, 1, max_bytes_ceiling, "maxBytes")?;
    }
    if let Some(v) = present_field(caller, val, "maxFrames")? {
        let n = read_number_option(caller, &v, &intr.boxed_number, "maxFrames")?;
        options.max_frames = bounded_u64(n, 1, u64::from(MAX_FRAMES_CEILING), "maxFrames")? as u32;
    }
    Ok(options)
}

fn read_number_option(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    boxed_number: &wasmtime::StructType,
    name: &str,
) -> wasmtime::Result<f64> {
    if !is_a(caller, val, boxed_number)? {
        return Err(type_error(format!("ws.exchange: {name} must be a number")));
    }
    read_boxed_number(caller, val, &format!("ws.exchange ({name})"))
}

fn read_subprotocols(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<Vec<String>> {
    let intr = intrinsic_types(&mut *caller)?;
    if !is_a(caller, val, &intr.array)? {
        return Err(type_error(
            "ws.exchange: subprotocols must be an array of strings",
        ));
    }
    let storage = ArrayStorage::read(caller, val)?;
    if storage.len as usize > MAX_SUBPROTOCOLS {
        return Err(range_error(format!(
            "ws.exchange: at most {MAX_SUBPROTOCOLS} subprotocols allowed (got {})",
            storage.len
        )));
    }
    let elems = storage.snapshot(caller)?;
    let mut out = Vec::with_capacity(elems.len());
    for elem in &elems {
        if !is_a(caller, elem, &intr.string)? {
            return Err(type_error("ws.exchange: each subprotocol must be a string"));
        }
        let units = string_code_unit_len(caller, elem, "ws.exchange (subprotocols)")?;
        if units > transport::MAX_SUBPROTOCOL_BYTES {
            return Err(range_error(format!(
                "ws.exchange: subprotocol tokens must be 1–{} bytes",
                transport::MAX_SUBPROTOCOL_BYTES
            )));
        }
        let token = read_string_arg(caller, elem, "ws.exchange (subprotocols)")?;
        if token.len() > transport::MAX_SUBPROTOCOL_BYTES {
            return Err(range_error(format!(
                "ws.exchange: subprotocol tokens must be 1–{} bytes",
                transport::MAX_SUBPROTOCOL_BYTES
            )));
        }
        out.push(token);
    }
    Ok(out)
}

fn read_match_json(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<BTreeMap<String, MatchScalar>> {
    let entries = object::bounded_plain_scalar_entries(
        caller,
        val,
        MAX_MATCH_JSON_ENTRIES,
        MAX_MATCH_JSON_BYTES,
        "ws.exchange (matchJson)",
    )?;
    if entries.is_empty() {
        return Err(range_error(
            "ws.exchange: matchJson must contain at least 1 property",
        ));
    }
    let mut map = BTreeMap::new();
    let mut json_obj = serde_json::Map::with_capacity(entries.len());
    for (key, scalar) in entries {
        let (match_val, json_val) = match scalar {
            PlainScalar::String(s) => {
                (MatchScalar::String(s.clone()), serde_json::Value::String(s))
            }
            PlainScalar::Number(n) => {
                let num = serde_json::Number::from_f64(n).ok_or_else(|| {
                    type_error("ws.exchange (matchJson): numeric values must be finite")
                })?;
                (MatchScalar::Number(n), serde_json::Value::Number(num))
            }
            PlainScalar::Bool(b) => (MatchScalar::Bool(b), serde_json::Value::Bool(b)),
            PlainScalar::Null => (MatchScalar::Null, serde_json::Value::Null),
        };
        json_obj.insert(key.clone(), json_val);
        map.insert(key, match_val);
    }
    let serialized =
        serde_json::to_vec(&serde_json::Value::Object(json_obj)).map_err(fatal_host_error)?;
    if serialized.len() > MAX_MATCH_JSON_BYTES {
        return Err(range_error(format!(
            "ws.exchange: matchJson exceeds maximum serialized size of {MAX_MATCH_JSON_BYTES} bytes"
        )));
    }
    Ok(map)
}

fn read_follow_ups(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<Vec<WsFollowUp>> {
    let intr = intrinsic_types(&mut *caller)?;
    if !is_a(caller, val, &intr.array)? {
        return Err(type_error(
            "ws.exchange: followUps must be an array of step objects",
        ));
    }
    let storage = ArrayStorage::read(caller, val)?;
    if storage.len as usize > MAX_FOLLOW_UPS {
        return Err(range_error(format!(
            "ws.exchange: at most {MAX_FOLLOW_UPS} follow-up steps allowed (got {})",
            storage.len
        )));
    }
    let elems = storage.snapshot(caller)?;
    let mut out = Vec::with_capacity(elems.len());
    let mut total_bytes: usize = 0;
    for (idx, elem) in elems.iter().enumerate() {
        if !is_a(caller, elem, &intr.object_shape)? {
            return Err(type_error(format!(
                "ws.exchange: followUps[{idx}] must be an object"
            )));
        }
        let Some(msg_val) = present_field(caller, elem, "message")? else {
            return Err(type_error(format!(
                "ws.exchange: followUps[{idx}].message is required"
            )));
        };
        let remaining = MAX_OUTBOUND_BYTES.saturating_sub(total_bytes);
        let message = read_single_message(caller, &msg_val, remaining)?;
        total_bytes = total_bytes.saturating_add(message.byte_len());

        let match_json = if let Some(v) = present_field(caller, elem, "matchJson")? {
            Some(read_match_json(caller, &v)?)
        } else {
            None
        };
        let inject_json = if let Some(v) = present_field(caller, elem, "injectJson")? {
            read_inject_json(caller, &v)?
        } else {
            BTreeMap::new()
        };
        let from_step = if let Some(v) = present_field(caller, elem, "fromStep")? {
            let n = read_number_option(
                caller,
                &v,
                &intr.boxed_number,
                &format!("followUps[{idx}].fromStep"),
            )?;
            Some(bounded_u64(n, 0, idx as u64, &format!("followUps[{idx}].fromStep"))? as u32)
        } else {
            None
        };
        out.push(WsFollowUp {
            message,
            match_json,
            inject_json,
            from_step,
        });
    }
    Ok(out)
}

fn read_inject_json(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<BTreeMap<String, String>> {
    let entries = object::bounded_plain_scalar_entries(
        caller,
        val,
        MAX_INJECT_JSON_ENTRIES,
        MAX_INJECT_JSON_BYTES,
        "ws.exchange (injectJson)",
    )?;
    if entries.is_empty() {
        return Err(range_error(
            "ws.exchange: injectJson must contain at least 1 property",
        ));
    }
    let mut map = BTreeMap::new();
    for (target_path, scalar) in entries {
        let PlainScalar::String(source_path) = scalar else {
            return Err(type_error(
                "ws.exchange (injectJson): every property value must be a JSON path string",
            ));
        };
        map.insert(target_path, source_path);
    }
    Ok(map)
}

fn bounded_u64(value: f64, min: u64, max: u64, name: &str) -> wasmtime::Result<u64> {
    if !value.is_finite() || value.fract() != 0.0 || value < min as f64 || value > max as f64 {
        return Err(range_error(format!(
            "ws.exchange: {name} must be a finite integer between {min} and {max}"
        )));
    }
    Ok((value as u64).clamp(min, max))
}

fn outbound_io_bytes(
    url: &str,
    headers: &[(String, String)],
    subprotocols: &[String],
    messages: &[WsFrame],
    follow_ups: &[WsFollowUp],
) -> u64 {
    let header_bytes: usize = headers.iter().map(|(k, v)| k.len() + v.len()).sum();
    let subprotocol_bytes: usize = subprotocols.iter().map(String::len).sum();
    let msg_bytes: usize = messages
        .iter()
        .map(WsFrame::byte_len)
        .chain(follow_ups.iter().map(|s| s.message.byte_len()))
        .sum();
    (url.len() + header_bytes + subprotocol_bytes + msg_bytes) as u64
}

fn request_payload<'a>(
    url: &str,
    headers: &[(String, String)],
    subprotocol_count: usize,
    message_count: u64,
    payload_bytes: u64,
    timeout_ms: u64,
) -> Payload<'a> {
    let (masked_headers, masked) = mask_headers(headers);
    // Subprotocol values are omitted from call_log meta because some WebSocket
    // APIs pass bearer tokens inside `Sec-WebSocket-Protocol`.
    Payload::meta(serde_json::json!({
        "url": mask_url(url),
        "headers": masked_headers,
        "subprotocol_count": subprotocol_count,
        "message_count": message_count,
        "payload_bytes": payload_bytes,
        "timeout_ms": timeout_ms,
    }))
    .with_size(payload_bytes)
    .with_masked(masked)
}

fn response_payload(result: &Result<WsOutcome, WsError>) -> Payload<'_> {
    match result {
        Ok(outcome) => Payload::meta(serde_json::json!({
            "kind": outcome.kind.as_str(),
            "skipped_frames": outcome.skipped_frames,
            "has_subprotocol": outcome.subprotocol.is_some(),
        }))
        .with_body(&outcome.payload),
        Err(error) => Payload::meta(serde_json::json!({
            "kind": error.kind(),
            "error": error.to_string(),
        })),
    }
}

fn ws_error_to_wasmtime(error: WsError) -> wasmtime::Error {
    let message = error.to_string();
    match error {
        WsError::TypeError(_) => type_error(message),
        WsError::RangeError(_) | WsError::TooLarge { .. } => range_error(message),
        WsError::Timeout => timeout_error(message),
        WsError::Internal(_) => fatal_host_error(message),
        WsError::Policy(_)
        | WsError::EgressDenied(_)
        | WsError::HandshakeStatus(_)
        | WsError::Protocol(_)
        | WsError::Network(_)
        | WsError::ClosedBeforeReply { .. }
        | WsError::NoMatchingFrame { .. } => wasmtime::Error::msg(message),
    }
}

fn write_reply_object(
    caller: &mut Caller<'_, StoreData>,
    reply: &WsReply,
) -> wasmtime::Result<Val> {
    let mut fields = BTreeMap::new();
    let kind_str = write_submilli_string_struct(caller, reply.kind.as_str())?.to_anyref();
    fields.insert("kind".to_string(), Val::AnyRef(Some(kind_str)));

    match reply.kind {
        WsFrameKind::Text => {
            let text = std::str::from_utf8(&reply.payload).map_err(|_| {
                fatal_host_error("ws.exchange: recorded text payload is not valid UTF-8")
            })?;
            let text_val = write_submilli_string_struct(caller, text)?.to_anyref();
            fields.insert("text".to_string(), Val::AnyRef(Some(text_val)));
        }
        WsFrameKind::Binary => {
            let bytes_val = write_submilli_uint8array_struct(caller, &reply.payload)?.to_anyref();
            fields.insert("bytes".to_string(), Val::AnyRef(Some(bytes_val)));
        }
    }

    let skipped = write_boxed_number_struct(caller, f64::from(reply.skipped_frames))?.to_anyref();
    fields.insert("skippedFrames".to_string(), Val::AnyRef(Some(skipped)));

    abi::new_object(caller, fields)
}

fn write_exchange_result(
    caller: &mut Caller<'_, StoreData>,
    outcome: WsOutcome,
) -> wasmtime::Result<Val> {
    let mut fields = BTreeMap::new();
    let kind_str = write_submilli_string_struct(caller, outcome.kind.as_str())?.to_anyref();
    fields.insert("kind".to_string(), Val::AnyRef(Some(kind_str)));

    match outcome.kind {
        WsFrameKind::Text => {
            let text = std::str::from_utf8(&outcome.payload).map_err(|_| {
                fatal_host_error("ws.exchange: recorded text payload is not valid UTF-8")
            })?;
            let text_val = write_submilli_string_struct(caller, text)?.to_anyref();
            fields.insert("text".to_string(), Val::AnyRef(Some(text_val)));
        }
        WsFrameKind::Binary => {
            let bytes_val = write_submilli_uint8array_struct(caller, &outcome.payload)?.to_anyref();
            fields.insert("bytes".to_string(), Val::AnyRef(Some(bytes_val)));
        }
    }

    if let Some(subprotocol) = &outcome.subprotocol {
        let proto_val = write_submilli_string_struct(caller, subprotocol)?.to_anyref();
        fields.insert("subprotocol".to_string(), Val::AnyRef(Some(proto_val)));
    }

    let skipped = write_boxed_number_struct(caller, f64::from(outcome.skipped_frames))?.to_anyref();
    fields.insert("skippedFrames".to_string(), Val::AnyRef(Some(skipped)));

    if !outcome.replies.is_empty() {
        let mut built = Vec::with_capacity(outcome.replies.len());
        for reply in &outcome.replies {
            built.push(write_reply_object(caller, reply)?);
        }
        let replies_val = abi::new_array(caller, &built)?;
        fields.insert("replies".to_string(), replies_val);
    }

    abi::new_object(caller, fields)
}

#[cfg(test)]
mod tests;
