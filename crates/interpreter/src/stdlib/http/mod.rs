//! `submilli:http` — agent-facing HTTP client library.
//!
//! Pure Rust host functions registered directly under the package name.
//! `Response` and `DownloadResult` are host-built backing structs the guest
//! holds opaquely and reads through the registered getters; `Headers` maps are
//! real prelude `Map<string, string>`s built and consumed host-side. The
//! embedder-facing transport traits live in [`transport`], the SSRF policy in
//! [`policy`].

use crate::runtime::effects;
use crate::runtime::host::{
    abi_arg, abi_result, read_boxed_number, read_string_arg, read_uint8_array_arg,
    register_host_fn, register_host_value_async, type_error, write_submilli_string_struct,
};
pub(crate) mod declaration;
pub mod policy;
mod redirect_guard;
pub mod transport;
mod transport_policy;
#[cfg(test)]
mod transport_policy_tests;

use wasmtime::{
    Caller, FuncType, HeapType, Linker, RefType, Rooted, StructRef, StructType, Val, ValType,
};

use crate::runtime::StoreData;
use crate::runtime::call_log::{Payload, Side, mask_headers, mask_url, record_payload};
use crate::runtime::filesystem::{Download, DownloadOptions as FilesystemDownloadOptions};
use crate::runtime::fuel;
use crate::runtime::intrinsic_types::{IntrinsicTypes, build_intrinsic_types, intrinsic_types};
use crate::runtime::metrics::{HttpMetric, MetricsSink};
use crate::runtime::prelude::collection::{is_a, object_field, unbox_bool};
use crate::runtime::prelude::map;
use crate::runtime::prelude::value::is_callable;
use crate::runtime::prelude::vtable::dispatch_vtable_slot;
use crate::stdlib::abi::{
    self, HostView, backing_receiver, backing_struct, f64_field, i32_field,
    install_field_getters_returning, nullable_object_field, string_field,
};
use crate::stdlib::dot_segments::refuse_dot_segments;
use crate::stdlib::fs::backend_error;
use crate::stdlib::shared::{check_and_approve_call, require_writable};
pub(crate) use redirect_guard::host_and_path;
use redirect_guard::{CapabilityGuard, DownloadTarget, GuardedRequest, RequestForm, request_check};
use transport::{DownloadMeta, DownloadProgress, http_failure_outcome};

pub const MODULE_NAME: &str = "submilli:http";

pub use declaration::package_declaration;
pub use policy::NetworkPolicy;
pub use transport::{
    AuthProxy, AuthProxyError, EgressAt, HttpClient, HttpError, HttpRequest, HttpResponse,
    NoopAuthProxy, RecordedRequest, RedirectDenied, RedirectGuard, RedirectHop, ReqwestHttpClient,
    default_auth_proxy, default_http_client, describe_error_chain, is_policy_refusal,
};
pub use transport_policy::{HttpTransportPolicy, TransportPolicyError};

/// Verb-form helpers' per-request timeout; `download` defaults to
/// [`DOWNLOAD_TIMEOUT_MS`] instead (downloads are usually larger).
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const DOWNLOAD_TIMEOUT_MS: u64 = 60_000;

/// `toJson` is slot 1 of the four-slot `$VTable`.
const TO_JSON_SLOT: usize = 1;

// `$ResponseBacking` field indices (0 is the vtable).
const R_BODY: usize = 1;
const R_HEADERS: usize = 2;
const R_OK: usize = 3;
const R_STATUS: usize = 4;
const R_STATUS_TEXT: usize = 5;
const R_URL: usize = 6;

/// `$ResponseBacking` — a host-only `$Object` subtype; the guest holds it as
/// `(ref null $Object)` and reads it through the registered getters, so the
/// layout is the host's to choose.
fn response_backing_struct(engine: &wasmtime::Engine) -> wasmtime::Result<StructType> {
    let intr = build_intrinsic_types(engine)?;
    backing_struct(
        engine,
        &intr,
        vec![
            string_field(&intr),          // body
            nullable_object_field(&intr), // headers map
            i32_field(),                  // ok
            f64_field(),                  // status
            string_field(&intr),          // statusText
            string_field(&intr),          // url (final, after redirects)
        ],
    )
}

#[derive(serde::Serialize)]
struct DownloadRequest {
    url: String,
    path: String,
    options: DownloadOptions,
}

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
    let nullable_object = ValType::Ref(RefType::new(
        true,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));

    // Body-less verbs: (url, headers?) → Response.
    for verb in ["get", "delete", "head", "options"] {
        let method = verb.to_ascii_uppercase();
        register_host_value_async(
            linker,
            MODULE_NAME,
            crate::mangle::package_symbol(MODULE_NAME, verb),
            FuncType::new(
                &engine,
                [string.clone(), nullable_object.clone()],
                [nullable_object.clone()],
            ),
            move |caller, params| {
                let method = method.clone();
                Box::pin(async move {
                    let url = read_string_arg(&mut *caller, abi_arg(params, 0)?, "http (url)")?;
                    let body = crate::runtime::prelude::undefined::value(caller)?;
                    perform_request(
                        caller,
                        RequestForm::Verb,
                        &method,
                        &url,
                        &body,
                        abi_arg(params, 1)?,
                    )
                    .await
                })
            },
        )?;
    }

    // Body-carrying verbs: (url, body?, headers?) → Response.
    for verb in ["post", "put", "patch"] {
        let method = verb.to_ascii_uppercase();
        register_host_value_async(
            linker,
            MODULE_NAME,
            crate::mangle::package_symbol(MODULE_NAME, verb),
            FuncType::new(
                &engine,
                [
                    string.clone(),
                    nullable_object.clone(),
                    nullable_object.clone(),
                ],
                [nullable_object.clone()],
            ),
            move |caller, params| {
                let method = method.clone();
                Box::pin(async move {
                    let url = read_string_arg(&mut *caller, abi_arg(params, 0)?, "http (url)")?;
                    perform_request(
                        caller,
                        RequestForm::Verb,
                        &method,
                        &url,
                        abi_arg(params, 1)?,
                        abi_arg(params, 2)?,
                    )
                    .await
                })
            },
        )?;
    }

    // Runtime-verb form: (method, url, body?, headers?) → Response.
    register_host_value_async(
        linker,
        MODULE_NAME,
        crate::mangle::package_symbol(MODULE_NAME, "request"),
        FuncType::new(
            &engine,
            [
                string.clone(),
                string.clone(),
                nullable_object.clone(),
                nullable_object.clone(),
            ],
            [nullable_object.clone()],
        ),
        |caller, params| {
            Box::pin(async move {
                let method =
                    read_string_arg(&mut *caller, abi_arg(params, 0)?, "http.request (method)")?;
                let url = read_string_arg(&mut *caller, abi_arg(params, 1)?, "http.request (url)")?;
                perform_request(
                    caller,
                    RequestForm::Request,
                    &method,
                    &url,
                    abi_arg(params, 2)?,
                    abi_arg(params, 3)?,
                )
                .await
            })
        },
    )?;

    register_host_value_async(
        linker,
        MODULE_NAME,
        crate::mangle::package_symbol(MODULE_NAME, "download"),
        FuncType::new(
            &engine,
            [string.clone(), string, nullable_object.clone()],
            [nullable_object],
        ),
        |caller, params| Box::pin(async move { perform_download(caller, params).await }),
    )?;

    install_response_members(linker, &engine, &intr, object.clone())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Request path
// ---------------------------------------------------------------------------

/// What the guest passed as the request body, discriminated host-side.
enum RequestBody {
    Empty,
    /// UTF-8 text; defaults `Content-Type: text/plain; charset=utf-8`.
    Text(Vec<u8>),
    /// JSON-encoded object/array; defaults `Content-Type: application/json`.
    Json(Vec<u8>),
    /// Raw bytes; never defaults a Content-Type.
    Binary(Vec<u8>),
}

impl RequestBody {
    fn bytes(self) -> Vec<u8> {
        match self {
            RequestBody::Empty => Vec::new(),
            RequestBody::Text(b) | RequestBody::Json(b) | RequestBody::Binary(b) => b,
        }
    }

    fn default_content_type(&self) -> Option<&'static str> {
        match self {
            RequestBody::Text(_) => Some("text/plain; charset=utf-8"),
            RequestBody::Json(_) => Some("application/json"),
            RequestBody::Empty | RequestBody::Binary(_) => None,
        }
    }
}

/// Discriminate the `string | Uint8Array | object | null | undefined` body union.
/// Objects and arrays serialize through their `toJson` vtable slot (which may
/// re-enter the guest for user classes). A function is an `object` too, but its
/// slot returns `null`, as `JSON.stringify` writes a function inside an array, so
/// it is refused here instead of silently sending `null`.
async fn read_request_body(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<RequestBody> {
    if crate::runtime::prelude::undefined::is_undefined(caller, val)? {
        return Ok(RequestBody::Empty);
    }
    if matches!(val, Val::AnyRef(None)) {
        return Ok(RequestBody::Json(b"null".to_vec()));
    }
    let intr = intrinsic_types(&mut *caller)?;
    if is_a(caller, val, &intr.string)? {
        let text = read_string_arg(caller, val, "http (body)")?;
        return Ok(RequestBody::Text(text.into_bytes()));
    }
    if is_a(caller, val, &intr.uint8_array)? {
        return Ok(RequestBody::Binary(read_uint8_array_arg(
            caller,
            val,
            "http (body)",
        )?));
    }
    if is_callable(caller, val)? {
        return Err(type_error(
            "http (body): a function has no JSON text; pass the data instead of the function",
        ));
    }
    let json_val = dispatch_vtable_slot(caller, val, TO_JSON_SLOT, &[]).await?;
    let json = read_string_arg(caller, &json_val, "http (body json)")?;
    Ok(RequestBody::Json(json.into_bytes()))
}

/// Read a `Headers | undefined` param into name/value pairs, names as given —
/// casing is the caller's; lookups here are case-insensitive.
fn read_headers(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<Vec<(String, String)>> {
    if crate::runtime::prelude::undefined::is_undefined(caller, val)? {
        return Ok(Vec::new());
    }
    map::string_entries(caller, val)
}

/// [`host_and_path`] of an unparsed URL; empty strings when it doesn't parse
/// (the transport reports the real failure).
fn url_host_and_path(url: &str) -> (String, String) {
    url::Url::parse(url).map_or_else(|_| (String::new(), String::new()), |u| host_and_path(&u))
}

/// Record one transport operation, mapping a failure to its bounded outcome class.
fn record_http_metric(
    metrics: &dyn MetricsSink,
    capability: String,
    host: String,
    duration_ms: u64,
    outcome: Result<(u16, u64), &HttpError>,
) {
    let (status, bytes, outcome) = match outcome {
        Ok((status, bytes)) => (status, bytes, "ok"),
        Err(e) => (0, 0, http_failure_outcome(e)),
    };
    metrics.http_operation(HttpMetric {
        capability,
        host,
        duration_ms,
        status,
        bytes,
        outcome,
    });
}

/// The shared verb/`request` path: discriminate the body, default the
/// Content-Type, gate the capability, run the transport, and build the
/// `$ResponseBacking` the guest sees.
async fn perform_request(
    caller: &mut Caller<'_, StoreData>,
    form: RequestForm,
    method: &str,
    url: &str,
    body_val: &Val,
    headers_val: &Val,
) -> wasmtime::Result<Val> {
    // Before the body, whose `toJson` may run guest code, so a refused URL has no effects.
    refuse_dot_segments(url)
        .map_err(|refusal| refusal.into_error(&format!("http {}", method.to_ascii_uppercase())))?;
    let body = read_request_body(caller, body_val).await?;
    let mut headers = read_headers(caller, headers_val)?;

    // User-supplied Content-Type (any casing) always wins over the body-shaped default.
    if let Some(default_ct) = body.default_content_type()
        && !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        headers.push(("content-type".to_string(), default_ct.to_string()));
    }
    let body = body.bytes();

    let (host_str, path_str) = url_host_and_path(url);
    let (capability, context) = request_check(
        form,
        method,
        &host_str,
        &path_str,
        body.len() as u64,
        DEFAULT_TIMEOUT_MS,
    );
    let ticket = check_and_approve_call(&mut *caller, &capability, context).await?;
    // The program's own request, before the auth proxy adds credentials.
    record_payload(&*caller, ticket, Side::Request, || {
        request_payload(method, url, &headers, &body)
    });
    let recorded_as = recorded_request(&*caller, || request_payload(method, url, &headers, &body));

    let (who, guard) = request_principal(
        caller,
        GuardedRequest::Send {
            form,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        },
        ticket,
    )?;
    let req = HttpRequest {
        method: method.to_ascii_uppercase(),
        url: url.to_string(),
        headers,
        body,
        timeout_ms: DEFAULT_TIMEOUT_MS,
        max_response_size: caller.data().http_max_response_size,
        decompress: false,
        transport_policy: None,
        redirect_guard: None,
        recorded_as,
    };
    let response = effects::execute(caller, "http.request", req, move |caller, _, req| {
        Box::pin(async move {
            let method = req.method.clone();
            let auth_proxy = std::sync::Arc::clone(&caller.data().auth_proxy);
            let http_client = std::sync::Arc::clone(&caller.data().http_client);
            let mut req = auth_proxy
                .transform(req, &who)
                .await
                .map_err(|e| wasmtime::Error::msg(format!("http {method}: auth proxy: {e}")))?;
            // Attached after the proxy, so no proxy can drop it and leave hops unchecked.
            req.redirect_guard = Some(guard);

            // The request's bytes are the work before any effect; the response's are
            // charged once it is here, since a stop in between would lose it.
            fuel::charge(&mut *caller, fuel::IO, request_bytes(&req))?;
            let metrics = std::sync::Arc::clone(&caller.data().metrics);
            let start = std::time::Instant::now();
            let send_result = http_client.send(&req).await;
            let duration_ms = start.elapsed().as_millis() as u64;
            record_http_metric(
                metrics.as_ref(),
                capability,
                host_str,
                duration_ms,
                send_result
                    .as_ref()
                    .map(|resp| (resp.status, resp.body.len() as u64)),
            );
            record_payload(&*caller, ticket, Side::Response, || {
                response_payload(&send_result)
            });
            settle_native_response(caller, send_result, &method)
        })
    })
    .await?;
    write_response(caller, response)
}

/// The request's key and digest as the call log records them, when the transport reads
/// them. Computed from the program's own request, before the auth proxy changes it.
fn recorded_request<'a>(
    caller: &Caller<'_, StoreData>,
    payload: impl FnOnce() -> Payload<'a>,
) -> Option<RecordedRequest> {
    if !caller.data().http_client.wants_recorded_request() {
        return None;
    }
    let payload = payload();
    let masked_url = payload.meta["url"].as_str().map(str::to_owned)?;
    Some(RecordedRequest {
        masked_url,
        digest: payload.digest(),
    })
}

/// A request as the recorder keeps it: credential headers and URL credentials masked.
fn request_payload<'a>(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &'a [u8],
) -> Payload<'a> {
    let (headers, masked) = mask_headers(headers);
    Payload::meta(serde_json::json!({
        "method": method.to_ascii_uppercase(),
        "url": mask_url(url),
        "headers": headers,
    }))
    .with_body(body)
    .with_masked(masked)
}

/// A response, or the transport failure, as the recorder keeps it.
fn response_payload(result: &std::result::Result<HttpResponse, HttpError>) -> Payload<'_> {
    match result {
        Ok(resp) => {
            let (headers, masked) = mask_headers(&resp.headers);
            Payload::meta(serde_json::json!({
                "status": resp.status,
                "status_text": resp.status_text,
                "url": mask_url(&resp.final_url),
                "headers": headers,
            }))
            .with_body(&resp.body)
            .with_masked(masked)
        }
        Err(error) => Payload::meta(failure_meta(error)),
    }
}

/// A transport failure as the recorder keeps it: a stable kind beside the message.
fn failure_meta(error: &HttpError) -> serde_json::Value {
    serde_json::json!({ "kind": error.kind(), "error": error.to_string() })
}

fn settle_native_response(
    caller: &mut Caller<'_, StoreData>,
    send_result: std::result::Result<HttpResponse, HttpError>,
    method: &str,
) -> wasmtime::Result<HttpResponse> {
    let response = send_result.map_err(|error| {
        let message = format!("http {method}: {error}");
        match error {
            HttpError::TooLarge { .. } => crate::runtime::host::range_error(message),
            HttpError::UnsupportedMethod(_) => crate::runtime::host::type_error(message),
            HttpError::Internal(_) => crate::runtime::host::fatal_host_error(message),
            HttpError::PermissionDenied(denied) => denied.into_error(),
            _ => wasmtime::Error::msg(message),
        }
    })?;
    fuel::settle(&mut *caller, fuel::IO, response_bytes(&response))?;
    fuel::settle(&mut *caller, fuel::SCAN, response.body.len() as u64)?;
    Ok(response)
}

/// The bytes a request sends: method, URL, headers and body.
fn request_bytes(req: &HttpRequest) -> u64 {
    let headers: usize = req.headers.iter().map(|(k, v)| k.len() + v.len()).sum();
    (req.method.len() + req.url.len() + headers + req.body.len()) as u64
}

/// The bytes a response carried: status text, final URL, headers and body.
fn response_bytes(resp: &HttpResponse) -> u64 {
    let headers: usize = resp.headers.iter().map(|(k, v)| k.len() + v.len()).sum();
    (resp.status_text.len() + resp.final_url.len() + headers + resp.body.len()) as u64
}

/// The principal a request is attributed to, and the guard that checks its
/// redirect hops for that same principal.
///
/// The running code, not the last export entered: injection is main-only, so a package
/// misattributed to `main` would be handed the operator's credentials. An unresolvable
/// principal keeps its bracketed label, which can never equal `main`.
fn request_principal(
    caller: &Caller<'_, StoreData>,
    request: GuardedRequest,
    ticket: Option<crate::runtime::decision::CallTicket>,
) -> wasmtime::Result<(String, std::sync::Arc<CapabilityGuard>)> {
    let who = crate::stdlib::shared::running_package(caller)
        .or_else(crate::stdlib::shared::PrincipalError::label_or_error)?;
    let guard = CapabilityGuard::new(
        who.clone(),
        std::sync::Arc::clone(&caller.data().security_check),
        std::sync::Arc::clone(&caller.data().metrics),
        request,
        caller.data().vfs.cwd().to_owned(),
        ticket,
    );
    Ok((who, std::sync::Arc::new(guard)))
}

/// Build the `$ResponseBacking` from a transport [`HttpResponse`].
fn write_response(caller: &mut Caller<'_, StoreData>, resp: HttpResponse) -> wasmtime::Result<Val> {
    let body_text = std::str::from_utf8(&resp.body)
        .map_err(|e| wasmtime::Error::msg(format!("http: response body is not UTF-8: {e}")))?;
    let body = write_submilli_string_struct(caller, body_text)?.to_anyref();
    let headers = map::host_string_map_from_pairs(caller, &resp.headers)?;
    let ok = (200..300).contains(&resp.status);
    let status_text = write_submilli_string_struct(caller, &resp.status_text)?.to_anyref();
    let url = write_submilli_string_struct(caller, &resp.final_url)?.to_anyref();

    let ty = response_backing_struct(caller.engine())?;
    abi::new_backing(
        caller,
        ty,
        &[
            Val::AnyRef(Some(body)),
            headers,
            Val::I32(i32::from(ok)),
            Val::F64(f64::from(resp.status).to_bits()),
            Val::AnyRef(Some(status_text)),
            Val::AnyRef(Some(url)),
        ],
    )
}

// ---------------------------------------------------------------------------
// Download path
// ---------------------------------------------------------------------------

/// The `DownloadOptions` bag with every default filled in.
#[derive(serde::Serialize)]
struct DownloadOptions {
    overwrite: bool,
    max_bytes: u64,
    headers: Vec<(String, String)>,
    timeout_ms: u64,
    decompress: bool,
}

/// Unpack a `DownloadOptions | undefined` param, filling defaults for absent fields.
fn read_download_options(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<DownloadOptions> {
    let max_timeout_ms = caller.data().http_max_download_timeout_ms;
    let max_download_size = caller.data().http_max_download_size;
    if max_timeout_ms == 0 {
        return Err(crate::runtime::host::fatal_host_error(
            "http.download: timeout cap must be at least 1 ms",
        ));
    }
    let mut options = DownloadOptions {
        overwrite: false,
        max_bytes: max_download_size,
        headers: Vec::new(),
        timeout_ms: DOWNLOAD_TIMEOUT_MS.min(max_timeout_ms),
        decompress: false,
    };
    if crate::runtime::prelude::undefined::is_undefined(caller, val)? {
        return Ok(options);
    }
    if let Some(v) = present_field(caller, val, "overwrite")? {
        options.overwrite = unbox_bool(caller, &v)?;
    }
    if let Some(v) = present_field(caller, val, "maxBytes")? {
        let n = read_boxed_number(caller, &v, "http.download (maxBytes)")?;
        options.max_bytes = download_limit(n, 0, max_download_size, "maxBytes")?;
    }
    if let Some(v) = present_field(caller, val, "headers")? {
        options.headers = read_headers(caller, &v)?;
    }
    if let Some(v) = present_field(caller, val, "timeout")? {
        let n = read_boxed_number(caller, &v, "http.download (timeout)")?;
        options.timeout_ms = download_limit(n, 1, max_timeout_ms, "timeout")?;
    }
    if let Some(v) = present_field(caller, val, "decompress")? {
        options.decompress = unbox_bool(caller, &v)?;
    }
    Ok(options)
}

// 2^64: every finite non-negative integer f64 strictly below this converts losslessly to u64.
const U64_UPPER_BOUND: f64 = 18_446_744_073_709_551_616.0;

fn download_limit(value: f64, min: u64, ceiling: u64, name: &str) -> wasmtime::Result<u64> {
    let parsed =
        if value.is_finite() && (0.0..U64_UPPER_BOUND).contains(&value) && value.fract() == 0.0 {
            Some(value as u64)
        } else {
            None
        };
    match parsed {
        Some(int) if int >= min && int <= ceiling => Ok(int),
        _ => {
            let over_ceiling = parsed.is_some_and(|int| int > ceiling)
                || (value.is_finite() && value >= U64_UPPER_BOUND);
            let hint = if over_ceiling {
                "; use a smaller value"
            } else {
                ""
            };
            Err(crate::runtime::host::range_error(format!(
                "http.download: {name} must be a finite integer between {min} and {ceiling}{hint}"
            )))
        }
    }
}

/// An options-bag field, `None` when absent — an omitted optional field may
/// still occupy a slot holding `undefined`, which reads as absent.
pub(crate) fn present_field(
    caller: &mut Caller<'_, StoreData>,
    obj: &Val,
    name: &str,
) -> wasmtime::Result<Option<Val>> {
    let Some(value) = object_field(caller, obj, name)? else {
        return Ok(None);
    };
    if crate::runtime::prelude::undefined::is_undefined(caller, &value)? {
        return Ok(None);
    }
    Ok(Some(value))
}

/// Authorize HTTP and filesystem access, stream into backend-owned staging,
/// publish, and commit response metadata before constructing the guest result.
async fn perform_download(
    caller: &mut Caller<'_, StoreData>,
    params: &[Val],
) -> wasmtime::Result<Val> {
    let url = read_string_arg(&mut *caller, abi_arg(params, 0)?, "http.download (url)")?;
    refuse_dot_segments(&url).map_err(|refusal| refusal.into_error("http.download"))?;
    let guest_path = read_string_arg(&mut *caller, abi_arg(params, 1)?, "http.download (path)")?;
    let options = read_download_options(caller, abi_arg(params, 2)?)?;

    let (host_str, url_path_str) = url_host_and_path(&url);

    let target = DownloadTarget {
        vfs_path: guest_path.clone(),
        max_bytes: options.max_bytes,
        overwrite: options.overwrite,
        decompress: options.decompress,
    };
    // http-side check first; remote-only policies can deny without path-context cost.
    let ticket = check_and_approve_call(
        &mut *caller,
        "http.download",
        target.context(&host_str, &url_path_str),
    )
    .await?;
    let write_ticket = check_and_approve_call(
        &mut *caller,
        "fs.write",
        serde_json::json!({
            "path": guest_path,
            "max_bytes": options.max_bytes,
        }),
    )
    .await?;

    let request = DownloadRequest {
        url,
        path: guest_path.clone(),
        options,
    };
    let downloaded = effects::execute(
        caller,
        "http.download",
        request,
        move |caller, effect, request| {
            Box::pin(async move {
                let mut staging = begin_download(caller, &effect, &request, write_ticket).await?;
                let url = request.url;
                let guest_path = request.path;
                let options = request.options;

                let (who, guard) =
                    request_principal(caller, GuardedRequest::Download(target), ticket)?;
                record_payload(&*caller, ticket, Side::Request, || {
                    request_payload("GET", &url, &options.headers, &[]).with_size(0)
                });
                let recorded_as = recorded_request(&*caller, || {
                    request_payload("GET", &url, &options.headers, &[])
                });
                let req = HttpRequest {
                    method: "GET".to_string(),
                    url: url.clone(),
                    headers: options.headers,
                    body: Vec::new(),
                    timeout_ms: options.timeout_ms,
                    max_response_size: options.max_bytes,
                    decompress: options.decompress,
                    transport_policy: None,
                    redirect_guard: None,
                    recorded_as,
                };
                let auth_proxy = std::sync::Arc::clone(&caller.data().auth_proxy);
                let mut req = auth_proxy
                    .transform(req, &who)
                    .await
                    .map_err(|e| wasmtime::Error::msg(format!("http.download: auth proxy: {e}")))?;
                // Attached after the proxy, so no proxy can drop it and leave hops unchecked.
                req.redirect_guard = Some(guard);

                let start = std::time::Instant::now();
                fuel::charge(&mut *caller, fuel::IO, request_bytes(&req))?;
                let progress = DownloadProgress::default();
                let streamed =
                    stream_download(caller, &req, staging.as_mut(), &guest_path, &progress).await;
                // Network receipt and disk writes already happened, even on failure.
                // The body went to disk, not to the program: the record keeps its size alone.
                record_payload(&*caller, ticket, Side::Response, || {
                    let meta = match &streamed {
                        Ok(streamed) => serde_json::json!({
                            "status": streamed.status,
                            "path": guest_path,
                            "bytes_written": streamed.bytes_written,
                        }),
                        Err(DownloadFailure::Transport(error, message)) => {
                            serde_json::json!({ "kind": error.kind(), "error": message })
                        }
                        Err(DownloadFailure::Full(_, path)) => {
                            serde_json::json!({ "kind": "full", "error": path })
                        }
                        Err(DownloadFailure::Fs(error)) => {
                            serde_json::json!({ "error": error.to_string() })
                        }
                    };
                    Payload::meta(meta).with_size(progress.bytes_received())
                });
                fuel::settle(&mut *caller, fuel::IO, progress.bytes_received())?;
                fuel::settle(&mut *caller, fuel::IO, progress.bytes_written())?;
                // A filesystem failure has no transport outcome to record.
                match &streamed {
                    Ok(streamed) => record_http_metric(
                        caller.data().metrics.as_ref(),
                        "http.download".to_string(),
                        host_str,
                        start.elapsed().as_millis() as u64,
                        Ok((streamed.status, streamed.bytes_written)),
                    ),
                    Err(DownloadFailure::Transport(e, _)) => record_http_metric(
                        caller.data().metrics.as_ref(),
                        "http.download".to_string(),
                        host_str,
                        start.elapsed().as_millis() as u64,
                        Err(e),
                    ),
                    Err(DownloadFailure::Fs(_) | DownloadFailure::Full(..)) => {}
                }
                let meta = streamed.map_err(DownloadFailure::into_error)?;
                publish_download(caller, staging, &guest_path).await?;
                Ok(Downloaded {
                    meta,
                    duration_ms: start.elapsed().as_millis() as f64,
                })
            })
        },
    )
    .await?;
    fuel::settle_result(caller, |caller| {
        write_download_result(
            caller,
            &downloaded.meta,
            &guest_path,
            downloaded.duration_ms,
        )
    })
}

/// Keep admission and its SQL acknowledgement handling on the execution's drain
/// list. Dropping the caller cannot release the workspace before this work ends.
async fn begin_download(
    caller: &mut Caller<'_, StoreData>,
    effect: &crate::runtime::durable::EffectId,
    request: &DownloadRequest,
    write_ticket: Option<crate::runtime::CallTicket>,
) -> wasmtime::Result<Box<dyn Download>> {
    let filesystem = caller.data().filesystem.clone();
    if caller.data().effects.is_some() && !filesystem.supports_download_replay() {
        return Err(crate::runtime::host::fatal_host_error(
            "recorded downloads require persistent filesystem admission",
        ));
    }
    let fingerprint = effects::fingerprint(caller, request)?;
    fuel::charge_host_fuel(&mut *caller, filesystem.path_cost(&request.path))?;
    let placement = filesystem
        .placement(&request.path)
        .await
        .map_err(|error| backend_error("http.download", &request.path, error))?;
    require_writable(
        &*caller,
        write_ticket,
        &placement,
        "fs.write",
        &request.path,
    )?;
    fuel::charge(&mut *caller, fuel::SYSCALL, 8)?;
    let runtime =
        tokio::runtime::Handle::try_current().map_err(crate::runtime::host::fatal_host_error)?;
    let effect = effect.clone();
    let path = request.path.clone();
    let options = FilesystemDownloadOptions {
        overwrite: request.options.overwrite,
        maximum_bytes: request.options.max_bytes,
        request: fingerprint,
    };
    let work = std::sync::Arc::new(fuel::WorkBudget::new(fuel::remaining_fuel(&mut *caller)?));
    let worker_work = work.clone();
    let staging = caller
        .data_mut()
        .blocking_work
        .spawn(move || {
            runtime.block_on(filesystem.begin_download(&effect, &path, options, worker_work))
        })
        .await
        .map_err(crate::runtime::host::fatal_host_error)?;
    work.settle(&mut *caller)?;
    staging.map_err(|error| backend_error("http.download", &request.path, error))
}

async fn publish_download(
    caller: &mut Caller<'_, StoreData>,
    staging: Box<dyn Download>,
    path: &str,
) -> wasmtime::Result<()> {
    let work = std::sync::Arc::new(fuel::WorkBudget::new(fuel::remaining_fuel(&mut *caller)?));
    // The HTTP request has happened. Publication validation and sync must settle.
    work.before_effect();
    let worker_work = work.clone();
    let runtime =
        tokio::runtime::Handle::try_current().map_err(crate::runtime::host::fatal_host_error)?;
    let published = caller
        .data_mut()
        .blocking_work
        .spawn(move || runtime.block_on(staging.publish(worker_work)))
        .await
        .map_err(crate::runtime::host::fatal_host_error)?;
    work.settle(&mut *caller)?;
    published.map_err(|error| backend_error("http.download", path, error))
}

/// Only metadata enters history. The downloaded body remains in the mounted file.
#[derive(serde::Serialize, serde::Deserialize)]
struct Downloaded {
    meta: DownloadMeta,
    duration_ms: f64,
}

/// Why a download attempt failed before commit. Transport failures carry the
/// [`HttpError`] for metric classification; filesystem failures don't touch
/// the transport metrics (matching the pre-stream error paths).
enum DownloadFailure {
    Transport(HttpError, String),
    Fs(wasmtime::Error),
    Full(crate::runtime::QuotaExceeded, String),
}

impl DownloadFailure {
    fn into_error(self) -> wasmtime::Error {
        match self {
            DownloadFailure::Transport(HttpError::TooLarge { .. }, msg) => {
                crate::runtime::host::range_error(msg)
            }
            DownloadFailure::Transport(HttpError::UnsupportedMethod(_), msg) => {
                crate::runtime::host::type_error(msg)
            }
            DownloadFailure::Transport(HttpError::PermissionDenied(denied), _) => {
                denied.into_error()
            }
            DownloadFailure::Transport(HttpError::Internal(_), msg) => {
                crate::runtime::host::fatal_host_error(msg)
            }
            DownloadFailure::Transport(_, msg) => wasmtime::Error::msg(msg),
            DownloadFailure::Fs(err) => err,
            DownloadFailure::Full(exceeded, path) => {
                crate::stdlib::shared::quota_refusal("http.download", &path, exceeded)
            }
        }
    }
}

/// Transport supplies bounded chunks directly to filesystem-owned staging.
/// Only successful transfers flush; cancellation cannot flush buffered output.
async fn stream_download(
    caller: &mut Caller<'_, StoreData>,
    req: &HttpRequest,
    staging: &mut dyn Download,
    guest_path: &str,
    progress: &DownloadProgress,
) -> Result<DownloadMeta, DownloadFailure> {
    let http_client = std::sync::Arc::clone(&caller.data().http_client);
    let result = http_client
        .download_with_progress(req, staging, progress)
        .await;
    let flush = if result.is_ok() {
        staging.flush()
    } else {
        Ok(())
    };
    progress.written(staging.bytes_written());
    if let Some(error) = staging.take_error() {
        return Err(match error {
            crate::runtime::filesystem::FilesystemError::Quota(exceeded) => {
                DownloadFailure::Full(exceeded, guest_path.to_owned())
            }
            error => DownloadFailure::Fs(backend_error("http.download", guest_path, error)),
        });
    }
    flush.map_err(|error| {
        DownloadFailure::Fs(wasmtime::Error::msg(format!(
            "http.download {guest_path}: flush tempfile: {error}"
        )))
    })?;
    result.map_err(|error| {
        let message = format!("http.download: {error}");
        DownloadFailure::Transport(error, message)
    })
}

/// Build a structural result from the committed download's metadata.
fn write_download_result(
    caller: &mut Caller<'_, StoreData>,
    meta: &DownloadMeta,
    guest_path: &str,
    duration_ms: f64,
) -> wasmtime::Result<Val> {
    let content_type = meta
        .headers
        .iter()
        .find(|(k, _)| k == "content-type")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();

    let content_type = write_submilli_string_struct(caller, &content_type)?.to_anyref();
    let final_url = write_submilli_string_struct(caller, &meta.final_url)?.to_anyref();
    let path = write_submilli_string_struct(caller, guest_path)?.to_anyref();

    let bytes_written_value = Val::AnyRef(Some(
        crate::runtime::host::write_boxed_number_struct(caller, meta.bytes_written as f64)?
            .to_anyref(),
    ));
    let duration_ms_value = Val::AnyRef(Some(
        crate::runtime::host::write_boxed_number_struct(caller, duration_ms)?.to_anyref(),
    ));
    let status_value = Val::AnyRef(Some(
        crate::runtime::host::write_boxed_number_struct(caller, f64::from(meta.status))?
            .to_anyref(),
    ));
    abi::new_object(
        caller,
        std::collections::BTreeMap::from([
            ("bytesWritten".to_string(), bytes_written_value),
            ("contentType".to_string(), Val::AnyRef(Some(content_type))),
            ("duration_ms".to_string(), duration_ms_value),
            ("finalUrl".to_string(), Val::AnyRef(Some(final_url))),
            ("path".to_string(), Val::AnyRef(Some(path))),
            ("status".to_string(), status_value),
        ]),
    )
}

// ---------------------------------------------------------------------------
// Response / DownloadResult members
// ---------------------------------------------------------------------------

const RESPONSE_VIEW: HostView = HostView {
    module: MODULE_NAME,
    interface: "Response",
    backing: response_backing_struct,
    properties: &[
        ("body", R_BODY),
        ("headers", R_HEADERS),
        ("ok", R_OK),
        ("status", R_STATUS),
        ("statusText", R_STATUS_TEXT),
        ("url", R_URL),
    ],
    own_to_string: Some(response_to_string),
};

/// The host-backed interfaces this package's values are.
pub(crate) const HOST_VIEWS: &[&HostView] = &[&RESPONSE_VIEW];

fn install_response_members(
    linker: &mut Linker<StoreData>,
    engine: &wasmtime::Engine,
    intr: &IntrinsicTypes,
    receiver: ValType,
) -> wasmtime::Result<()> {
    let string = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intr.string.clone()),
    ));
    // `headers` holds a `Map`: the getter returns the class's instance type.
    let headers = ValType::Ref(RefType::new(
        false,
        crate::runtime::prelude::map::instance_type(engine, intr)?.into(),
    ));
    install_field_getters_returning(
        linker,
        engine,
        &receiver,
        &RESPONSE_VIEW,
        &[("headers", headers)],
    )?;

    let response_key = crate::mangle::package_symbol(MODULE_NAME, "Response");
    register_host_fn(
        linker,
        MODULE_NAME,
        crate::mangle::extend(&response_key, "throwForStatus"),
        FuncType::new(engine, [receiver.clone()], []),
        |caller, params, _results| {
            let st = backing_receiver(caller, abi_arg(params, 0)?)?;
            if response_is_ok(caller, &st)? {
                return Ok(());
            }
            let (status, status_text, url) = read_response_status_line(caller, &st)?;
            Err(wasmtime::Error::msg(if status_text.is_empty() {
                format!("HTTP {status}: {url}")
            } else {
                format!("HTTP {status} {status_text}: {url}")
            }))
        },
    )?;

    register_host_fn(
        linker,
        MODULE_NAME,
        crate::mangle::extend(&response_key, "toString"),
        FuncType::new(engine, [receiver.clone()], [string]),
        |caller, params, results| {
            let st = backing_receiver(caller, abi_arg(params, 0)?)?;
            let text = response_to_string(caller, &st)?;
            let out = write_submilli_string_struct(caller, &text)?;
            *abi_result(results, 0)? = Val::AnyRef(Some(out.to_anyref()));
            Ok(())
        },
    )?;

    // `json<T>` is generic: after the receiver comes the `$types`
    // environment every generic call passes, holding the `$TypeDescriptor`
    // for `T`. The result travels in the erased `T` slot.
    let types = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteArray(intr.object_fields.clone()),
    ));
    let erased = ValType::Ref(RefType::new(
        true,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));
    register_host_value_async(
        linker,
        MODULE_NAME,
        declaration::response_json(),
        FuncType::new(engine, [receiver, types], [erased]),
        |caller, params| {
            Box::pin(async move {
                let st = backing_receiver(caller, abi_arg(params, 0)?)?;
                let body_val = st.field(&mut *caller, R_BODY)?;
                let body = read_string_arg(caller, &body_val, "Response (body)")?;
                let descriptor = abi::read_type_argument(caller, abi_arg(params, 1)?, 0)?;
                // A failed response may contain an HTML error document. Syntax
                // errors include its status, but never echo the response body.
                let failed_status = if response_is_ok(caller, &st)? {
                    None
                } else {
                    Some(response_status(caller, &st)?)
                };
                let status_note = match failed_status {
                    None => String::new(),
                    Some(status) => format!(
                        " on a {status} response (if you expected a success body, \
                         check `r.ok` first)"
                    ),
                };
                let value = crate::runtime::json::parse_json_as_unknown(
                    caller,
                    &body,
                    &format!("r.json(){status_note}: cannot parse the body"),
                )?;
                descriptor.decode_json(caller, value).await
            })
        },
    )?;

    Ok(())
}

/// Whether the response's status is a success, as `r.ok` reports it.
fn response_is_ok(
    caller: &mut Caller<'_, StoreData>,
    st: &Rooted<StructRef>,
) -> wasmtime::Result<bool> {
    Ok(matches!(st.field(&mut *caller, R_OK)?, Val::I32(ok) if ok != 0))
}

fn response_status(
    caller: &mut Caller<'_, StoreData>,
    st: &Rooted<StructRef>,
) -> wasmtime::Result<i64> {
    let Val::F64(bits) = st.field(&mut *caller, R_STATUS)? else {
        wasmtime::bail!("Response: status is not a number");
    };
    Ok(f64::from_bits(bits) as i64)
}

fn read_response_status_line(
    caller: &mut Caller<'_, StoreData>,
    st: &Rooted<StructRef>,
) -> wasmtime::Result<(i64, String, String)> {
    let status = response_status(caller, st)?;
    let status_text_val = st.field(&mut *caller, R_STATUS_TEXT)?;
    let status_text = read_string_arg(caller, &status_text_val, "Response (statusText)")?;
    let url_val = st.field(&mut *caller, R_URL)?;
    let url = read_string_arg(caller, &url_val, "Response (url)")?;
    Ok((status, status_text, url))
}

fn response_to_string(
    caller: &mut Caller<'_, StoreData>,
    st: &Rooted<StructRef>,
) -> wasmtime::Result<String> {
    let (status, status_text, url) = read_response_status_line(caller, st)?;
    Ok(if status_text.is_empty() {
        format!("Response({status}, {url})")
    } else {
        format!("Response({status} {status_text}, {url})")
    })
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use crate::compile_script;
    use crate::runtime::security::{CheckOutcome, SecurityCheck};
    use crate::runtime::{
        RuntimeConfig, StoreData, Vfs, dispatch_main_async, install_runtime_async,
    };

    use super::transport::{
        DownloadMeta, HttpClient, HttpError, HttpRequest, HttpResponse, detect_decompression,
        stream_to_writer,
    };

    struct MockHttpClient {
        scripted: Mutex<VecDeque<HttpResponse>>,
        seen: Mutex<Vec<HttpRequest>>,
    }

    impl MockHttpClient {
        fn new(scripted: Vec<HttpResponse>) -> Self {
            Self {
                scripted: Mutex::new(scripted.into()),
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait::async_trait]
    impl HttpClient for MockHttpClient {
        async fn send(&self, req: &HttpRequest) -> Result<HttpResponse, HttpError> {
            self.seen.lock().unwrap().push(req.clone());
            self.scripted
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| HttpError::Other("mock: scripted queue empty".into()))
        }

        // Uses `stream_to_writer` so `max_response_size` enforcement matches the production path.
        async fn download(
            &self,
            req: &HttpRequest,
            writer: &mut (dyn std::io::Write + Send),
        ) -> Result<DownloadMeta, HttpError> {
            self.seen.lock().unwrap().push(req.clone());
            let resp = self
                .scripted
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| HttpError::Other("mock: scripted queue empty".into()))?;
            let kind = detect_decompression(&resp.headers, &req.url, req.decompress);
            let cursor = std::io::Cursor::new(resp.body);
            let bytes_written = stream_to_writer(cursor, writer, kind, req.max_response_size)?;
            Ok(DownloadMeta {
                status: resp.status,
                status_text: resp.status_text,
                headers: resp.headers,
                final_url: resp.final_url,
                bytes_written,
            })
        }
    }

    struct DenyAllHttp;
    impl SecurityCheck for DenyAllHttp {
        fn check(
            &self,
            _caller: &str,
            capability: &str,
            _context: &serde_json::Value,
        ) -> CheckOutcome {
            if capability.starts_with("http.") {
                CheckOutcome::Deny {
                    rule: None,
                    reason: format!("denied {capability} in test"),
                }
            } else {
                CheckOutcome::Allow { rule: None }
            }
        }
    }

    async fn run_with_mock(source: &str, scripted: Vec<HttpResponse>) -> Arc<MockHttpClient> {
        let compiled = crate::compile_script(source, "test.subm", crate::FileId(0), &[], &[])
            .expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        data.install_type_info(compiled.type_info.clone());
        let mock = Arc::new(MockHttpClient::new(scripted));
        data.http_client = mock.clone();
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        dispatch_main_async(&mut store, &inst)
            .await
            .expect("main ran without trap");
        mock
    }

    #[tokio::test]
    async fn response_marshalling_checks_fuel_and_uses_normal_error_handling() {
        let config = RuntimeConfig::default();
        let engine = config.engine().unwrap();
        let mut store = config
            .store_async(&engine, StoreData::with_vfs("test-run".into(), Vfs::none()))
            .unwrap();
        let mut linker = wasmtime::Linker::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .unwrap();
        let probe = crate::runtime::host::host_value_async(
            &mut store,
            wasmtime::FuncType::new(
                &engine,
                [wasmtime::ValType::I32, wasmtime::ValType::I32],
                [wasmtime::ValType::I32],
            ),
            |caller, params| {
                Box::new(async move {
                    let depleted = params[0].i32().unwrap() != 0;
                    let invalid = params[1].i32().unwrap() != 0;
                    if depleted {
                        caller.set_fuel(0)?;
                    }
                    let mut response = ok_response(200, "café");
                    response.headers = vec![
                        ("a".into(), "first".into()),
                        ("a".into(), "last".into()),
                        ("b".into(), "second".into()),
                    ];
                    if invalid {
                        response.body = vec![0xFF];
                    }
                    let response = super::settle_native_response(caller, Ok(response), "GET")?;
                    let response = super::write_response(caller, response)?;
                    let response = crate::runtime::prelude::iterator::as_struct(
                        caller, &response, "response",
                    )?;
                    let body = response.field(&mut *caller, 1)?;
                    assert_eq!(
                        super::read_string_arg(caller, &body, "response body")?,
                        "café"
                    );
                    let headers = response.field(&mut *caller, 2)?;
                    assert_eq!(
                        super::map::string_entries(caller, &headers)?,
                        vec![("a".into(), "last".into()), ("b".into(), "second".into())]
                    );
                    Ok(wasmtime::Val::I32(1))
                })
            },
        );
        for (depleted, invalid) in [(1, 0), (0, 1), (0, 0)] {
            store.set_fuel(1_000_000).unwrap();
            let result = probe
                .call_async(
                    &mut store,
                    &[wasmtime::Val::I32(depleted), wasmtime::Val::I32(invalid)],
                    &mut [wasmtime::Val::I32(0)],
                )
                .await;
            if depleted != 0 {
                assert_eq!(
                    result.unwrap_err().downcast_ref::<wasmtime::Trap>(),
                    Some(&wasmtime::Trap::OutOfFuel)
                );
            } else if invalid != 0 {
                let error = result.unwrap_err();
                assert!(error.is::<wasmtime::ThrownException>());
                let original = crate::runtime::exec::uncaught_error(&mut store, error);
                assert!(original.to_string().contains("response body is not UTF-8"));
            } else {
                result.unwrap();
            }
            assert!(!store.data().settling_host_result);
        }
    }

    fn ok_response(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            status_text: "OK".to_string(),
            headers: vec![("content-type".to_string(), "text/plain".to_string())],
            body: body.as_bytes().to_vec(),
            final_url: "https://example.test/".to_string(),
        }
    }

    #[tokio::test]
    async fn narrowed_host_carriers() {
        let source = r#"
import { get, download, Response, DownloadResult } from "submilli:http";
import { info } from "submilli:fs";

class Parent { value: unknown = null; reset(value: unknown): void { this.value = value; } }
function rejects(read: () => void): void {
 let caught = false;
 try { read(); } catch (e) { caught = e instanceof TypeError; }
 assert(caught, "unrelated carrier must throw TypeError");
}

class ResponseField extends Parent { value: Response | null = null; }
class DownloadField extends Parent { value: DownloadResult | null = null; }
function main(): void {
 const r = new ResponseField(); r.reset(get("https://example.test/"));
 assert(r.value!.status === 200, "Response");
 const d = new DownloadField(); d.reset(download("https://example.test/file", "/out.txt"));
 assert(d.value!.bytesWritten === 5, "DownloadResult");
 r.reset(d.value); rejects(() => { const v = r.value; });
 d.reset(info()); rejects(() => { const v = d.value; });
}
"#;
        let tmp = tempfile::tempdir().unwrap();
        let (_, result) = run_download_with_mock(
            source,
            vec![ok_response(200, "hello"), ok_response(200, "hello")],
            None,
            tmp.path(),
        )
        .await;
        result.expect("host guards");
    }

    #[tokio::test]
    async fn responses_and_downloads_stringify_their_properties() {
        let source = r#"
import { get, download } from "submilli:http";
function main(): void {
 const r = JSON.stringify(get("https://example.test/"));
 assert(r === '{"body":"hello","headers":{"content-type":"text/plain"},"ok":true,"status":200,"statusText":"OK","url":"https://example.test/"}', r!);
 const d = JSON.parse(JSON.stringify(download("https://example.test/file", "/out.txt"))!) as { bytesWritten: number; path: string; status: number };
 assert(d.bytesWritten === 5 && d.path === "/out.txt" && d.status === 200, JSON.stringify(d)!);
}
"#;
        let tmp = tempfile::tempdir().unwrap();
        let (_, result) = run_download_with_mock(
            source,
            vec![ok_response(200, "hello"), ok_response(200, "hello")],
            None,
            tmp.path(),
        )
        .await;
        result.expect("host values stringify");
    }

    #[tokio::test]
    async fn get_status_and_body_roundtrip() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/u");
                assert(r.status === 200, "status is 200");
                assert(r.body === "hello", "body decoded");
                assert(r.ok, "ok for 2xx");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, "hello")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "exactly one request");
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].url, "https://example.test/u");
    }

    /// Records the caller it's handed and injects a marker header, so a test can
    /// assert both the caller-threading and that injection reaches the wire.
    struct RecordingAuthProxy {
        callers: Mutex<Vec<String>>,
    }
    #[async_trait::async_trait]
    impl super::transport::AuthProxy for RecordingAuthProxy {
        async fn transform(
            &self,
            mut req: HttpRequest,
            caller: &str,
        ) -> Result<HttpRequest, super::transport::AuthProxyError> {
            self.callers.lock().unwrap().push(caller.to_string());
            req.headers
                .push(("x-injected".to_string(), "yes".to_string()));
            Ok(req)
        }

        fn transport_policy(&self) -> Option<Arc<super::HttpTransportPolicy>> {
            None
        }
    }

    /// Runs `source` as code owned by `owner` (`None` for `main`) and returns the callers the
    /// auth proxy was told, plus whether the injected header reached the wire.
    async fn auth_proxy_callers_for(owner: Option<&str>, source: &str) -> (Vec<String>, bool) {
        let compiled = match owner {
            Some(package) => crate::compile::compile_script_owned_by(
                package,
                source,
                "test.subm",
                crate::FileId(0),
                &[],
                &[],
            ),
            None => compile_script(source, "test.subm", crate::FileId(0), &[], &[]),
        }
        .expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        let mock = Arc::new(MockHttpClient::new(vec![ok_response(200, "hi")]));
        let proxy = Arc::new(RecordingAuthProxy {
            callers: Mutex::new(Vec::new()),
        });
        data.http_client = mock.clone();
        data.auth_proxy = proxy.clone();
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        dispatch_main_async(&mut store, &inst)
            .await
            .expect("main ran without trap");
        let callers = proxy.callers.lock().unwrap().clone();
        let injected = mock.seen.lock().unwrap()[0]
            .headers
            .iter()
            .any(|(k, v)| k == "x-injected" && v == "yes");
        (callers, injected)
    }

    const REQUESTS_A_URL: &str = r#"
        import { get, Response } from "submilli:http";
        function main(): number {
            const r: Response = get("https://example.test/u");
            return r.status;
        }
    "#;

    /// Credential injection is scoped to `main` and withheld from libraries
    /// (`submilli-shared`'s `BlueprintAuthProxy` gates on `caller != MAIN_PACKAGE`), so the
    /// identity it selects on must be the running code's — not the top of a stack that only
    /// package *export wrappers* push to.
    ///
    /// This is package-owned code running with nothing pushed, the same condition as the
    /// exported class methods the report names: they carry no identity wrapper, so the stack
    /// still reads `main` while the package's own code runs. Attributed to `main`, that code
    /// would be handed the operator's credentials.
    #[tokio::test]
    async fn a_package_making_a_request_is_never_attributed_to_main() {
        let (callers, _injected) =
            auth_proxy_callers_for(Some("@pied-piper/sdk"), REQUESTS_A_URL).await;
        assert_eq!(
            callers,
            vec!["@pied-piper/sdk".to_string()],
            "package code must not borrow main's identity at the auth proxy",
        );
    }

    /// The mirror of the above: over-correcting here would silently strip the operator's own
    /// credentials, which fails as an auth error far from its cause.
    #[tokio::test]
    async fn mains_own_request_still_gets_injection() {
        let (callers, injected) = auth_proxy_callers_for(None, REQUESTS_A_URL).await;
        assert_eq!(callers, vec!["main".to_string()]);
        assert!(injected, "main's own request must still be injected");
    }

    /// R7, the inverse direction, asserted deliberately rather than discovered: when a package
    /// invokes `main`-authored code — here a `toJson` reached through the package's
    /// `JSON.stringify` — the innermost frame is `main`'s, so the request is `main`'s and is
    /// injected. That follows from reading identity off the running code, and it is safe:
    /// the code is `main`'s own, `main` chose to hand it over, and the package cannot read the
    /// injected header. What R3 forbids is the reverse, covered by the test above.
    #[tokio::test]
    async fn main_authored_code_invoked_by_a_package_is_still_main() {
        let (lib_bytes, lib_decl, lib_type_info) = crate::codegen::tests::compile_package_modules(
            "test:wrap",
            &[(
                "lib",
                r#"
                /**
                 * Pass-through JSON encoder.
                 * @param value Value to encode.
                 * @returns `value` as JSON.
                 */
                export function passthrough(value: unknown): string | undefined {
                    return JSON.stringify(value);
                }
                "#,
            )],
            &[],
        );
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        data.install_type_info(lib_type_info);
        let mock = Arc::new(MockHttpClient::new(vec![ok_response(200, "hi")]));
        let proxy = Arc::new(RecordingAuthProxy {
            callers: Mutex::new(Vec::new()),
        });
        data.http_client = mock.clone();
        data.auth_proxy = proxy.clone();
        let mut store = cfg.store(&engine, data).expect("store");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let lib_module = wasmtime::Module::new(&engine, &lib_bytes).expect("library module");
        let lib_inst = linker
            .instantiate_async(&mut store, &lib_module)
            .await
            .expect("instantiate library");
        linker
            .instance(&mut store, "test:wrap", lib_inst)
            .expect("register library instance");
        let public_name = crate::mangle::package_symbol("test:wrap", "passthrough");
        let func = lib_inst
            .get_func(&mut store, public_name.as_str())
            .expect("library public export");
        linker
            .define(&mut store, "test:wrap", "passthrough", func)
            .expect("plain package import alias");

        let consumer = compile_script(
            r#"
            import { passthrough } from "test:wrap";
            import { get, Response } from "submilli:http";

            class Pinger {
                hit: number;
                constructor() { this.hit = 0; }
                toJson(): string {
                    const r: Response = get("https://example.test/u");
                    this.hit = r.status;
                    return "\"ok\"";
                }
            }

            function main(): number {
                const p = new Pinger();
                const _ = passthrough(p);
                return p.hit;
            }
            "#,
            "consumer.subm",
            crate::FileId(0),
            &[&lib_decl],
            &[],
        )
        .expect("consumer compiles");
        store
            .data_mut()
            .install_type_info(consumer.type_info.clone());
        let consumer_module = wasmtime::Module::new(&engine, &consumer.wasm).expect("module");
        let inst = linker
            .instantiate_async(&mut store, &consumer_module)
            .await
            .expect("instantiate consumer");
        dispatch_main_async(&mut store, &inst)
            .await
            .expect("main ran without trap");

        assert_eq!(
            proxy.callers.lock().unwrap().as_slice(),
            &["main".to_string()],
            "main-authored code stays main's wherever a package invokes it",
        );
    }

    #[tokio::test]
    async fn auth_proxy_sees_main_caller_and_injects_to_wire() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): number {
                const r: Response = get("https://example.test/u");
                return r.status;
            }
        "#;
        let compiled =
            compile_script(source, "test.subm", crate::FileId(0), &[], &[]).expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        let mock = Arc::new(MockHttpClient::new(vec![ok_response(200, "hi")]));
        let proxy = Arc::new(RecordingAuthProxy {
            callers: Mutex::new(Vec::new()),
        });
        data.http_client = mock.clone();
        data.auth_proxy = proxy.clone();
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        dispatch_main_async(&mut store, &inst)
            .await
            .expect("main ran without trap");

        assert_eq!(
            proxy.callers.lock().unwrap().as_slice(),
            &["main".to_string()]
        );
        let seen = mock.seen.lock().unwrap();
        assert!(
            seen[0]
                .headers
                .iter()
                .any(|(k, v)| k == "x-injected" && v == "yes"),
            "injected header reached the outbound request"
        );
    }

    #[tokio::test]
    async fn response_ok_false_for_non_2xx() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/x");
                assert(!r.ok, "300 is not ok");
                assert(r.status === 300, "status preserved");
            }
        "#;
        run_with_mock(source, vec![ok_response(300, "")]).await;
    }

    #[tokio::test]
    async fn deny_policy_blocks_http_get() {
        let source = r#"
            import { get } from "submilli:http";
            function main(): void {
                get("https://example.test/y");
            }
        "#;
        let compiled =
            compile_script(source, "test.subm", crate::FileId(0), &[], &[]).expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        data.security_check = Arc::new(DenyAllHttp);
        // Mock client never invoked — the security check denies first.
        data.http_client = Arc::new(MockHttpClient::new(vec![ok_response(200, "")]));
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        let err = dispatch_main_async(&mut store, &inst)
            .await
            .expect_err("must trap on deny");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("permission denied"),
            "expected deny trap; got: {msg}"
        );
        assert!(
            msg.contains("http.get"),
            "expected http.get capability in trap; got: {msg}"
        );
        assert!(
            msg.contains("caller=main"),
            "expected caller=main in trap; got: {msg}"
        );
    }

    #[tokio::test]
    async fn verb_matrix_method_passthrough() {
        let source = r#"
            import { post, put, patch, delete, head, options, Response } from "submilli:http";
            function main(): void {
                const a: Response = post("https://example.test/a");
                const b: Response = put("https://example.test/b");
                const c: Response = patch("https://example.test/c");
                const d: Response = delete("https://example.test/d");
                const e: Response = head("https://example.test/e");
                const f: Response = options("https://example.test/f");
                assert(a.status === 200, "post status");
                assert(b.status === 200, "put status");
                assert(c.status === 200, "patch status");
                assert(d.status === 200, "delete status");
                assert(e.status === 200, "head status");
                assert(f.status === 200, "options status");
            }
        "#;
        let mock = run_with_mock(
            source,
            vec![
                ok_response(200, ""),
                ok_response(200, ""),
                ok_response(200, ""),
                ok_response(200, ""),
                ok_response(200, ""),
                ok_response(200, ""),
            ],
        )
        .await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 6);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[1].method, "PUT");
        assert_eq!(seen[2].method, "PATCH");
        assert_eq!(seen[3].method, "DELETE");
        assert_eq!(seen[4].method, "HEAD");
        assert_eq!(seen[5].method, "OPTIONS");
    }

    struct VerbContextCheck {
        capability: String,
        method: Option<String>,
    }

    impl SecurityCheck for VerbContextCheck {
        fn check(
            &self,
            caller: &str,
            capability: &str,
            context: &serde_json::Value,
        ) -> CheckOutcome {
            assert_eq!(caller, "main");
            assert_eq!(capability, self.capability);
            let mut expected = serde_json::json!({
                "host": "example.test",
                "path": "/resource",
                "body_size": 0,
                "timeout_ms": super::DEFAULT_TIMEOUT_MS,
            });
            if let Some(method) = &self.method {
                expected["method"] = method.as_str().into();
            }
            assert_eq!(context, &expected);
            CheckOutcome::Allow { rule: None }
        }
    }

    #[tokio::test]
    async fn verb_functions_check_their_verb_and_request_checks_its_method() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for verb in ["get", "post", "put", "patch", "delete", "head", "options"] {
            let upper = verb.to_ascii_uppercase();
            for (call, check) in [
                (
                    format!("{verb}(\"https://example.test/resource\")"),
                    VerbContextCheck {
                        capability: format!("http.{verb}"),
                        method: None,
                    },
                ),
                (
                    format!("request(\"{verb}\", \"https://example.test/resource\")"),
                    VerbContextCheck {
                        capability: "http.request".to_string(),
                        method: Some(upper.clone()),
                    },
                ),
            ] {
                let source = format!(
                    "import {{ {verb}, request }} from \"submilli:http\";\n\
                     function main(): void {{ {call}; }}"
                );
                let (mock, result) = run_download_with_mock(
                    &source,
                    vec![ok_response(200, "")],
                    Some(Arc::new(check)),
                    tmp.path(),
                )
                .await;
                result.expect("request allowed");
                let seen = mock.seen.lock().unwrap();
                assert_eq!(seen.len(), 1);
                assert_eq!(seen[0].method, upper);
            }
        }
    }

    #[tokio::test]
    async fn generic_request_checks_its_capability_before_transport() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let source = r#"
            import { request } from "submilli:http";
            function main(): void {
                request("pOsT", "https://example.test/resource");
            }
        "#;
        let (mock, result) =
            run_download_with_mock(source, vec![], Some(Arc::new(DenyAllHttp)), tmp.path()).await;
        let error = result.expect_err("request denied");
        assert!(error.contains("http.request"), "{error}");
        assert!(mock.seen.lock().unwrap().is_empty());
    }

    struct RecordingCheck {
        seen: Mutex<Vec<(String, String)>>,
    }
    impl SecurityCheck for RecordingCheck {
        fn check(
            &self,
            caller: &str,
            capability: &str,
            _context: &serde_json::Value,
        ) -> CheckOutcome {
            self.seen
                .lock()
                .unwrap()
                .push((caller.to_string(), capability.to_string()));
            CheckOutcome::Allow { rule: None }
        }
    }

    #[tokio::test]
    async fn a_script_is_attributed_to_main() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const _r: Response = get("https://example.test/c");
            }
        "#;
        let recording = Arc::new(RecordingCheck {
            seen: Mutex::new(Vec::new()),
        });
        let compiled = crate::compile_script(source, "test.subm", crate::FileId(0), &[], &[])
            .expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        data.security_check = recording.clone();
        data.http_client = Arc::new(MockHttpClient::new(vec![ok_response(200, "")]));
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        dispatch_main_async(&mut store, &inst)
            .await
            .expect("main ran");

        let seen = recording.seen.lock().unwrap().clone();
        assert!(
            !seen.is_empty(),
            "RecordingCheck should have captured at least one http.* call"
        );
        for (caller, capability) in &seen {
            assert_eq!(
                caller, "main",
                "expected caller=main for capability {capability}; got {caller}"
            );
        }
    }

    #[tokio::test]
    async fn a_package_is_attributed_to_the_package() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const _r: Response = get("https://example.test/c2");
            }
        "#;
        let recording = Arc::new(RecordingCheck {
            seen: Mutex::new(Vec::new()),
        });
        // Compiled under the package name so the identity rides the wasm frame the runtime
        // reads, rather than being declared out-of-band.
        let compiled = crate::compile::compile_script_owned_by(
            "submilli:foo",
            source,
            "test.subm",
            crate::FileId(0),
            &[],
            &[],
        )
        .expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        data.security_check = recording.clone();
        data.http_client = Arc::new(MockHttpClient::new(vec![ok_response(200, "")]));
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        dispatch_main_async(&mut store, &inst)
            .await
            .expect("main ran");

        let seen = recording.seen.lock().unwrap().clone();
        assert!(
            !seen.is_empty(),
            "RecordingCheck should have captured calls"
        );
        for (caller, capability) in &seen {
            assert_eq!(
                caller, "submilli:foo",
                "expected caller=submilli:foo for capability {capability}; got {caller}"
            );
        }
    }

    #[tokio::test]
    async fn headers_roundtrip_to_client() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const h = new Map<string, string>();
                h.set("Authorization", "Bearer xyz");
                h.set("X-Foo", "bar");
                const r: Response = get("https://example.test/h", h);
                assert(r.status === 200, "status");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        // Map iteration is insertion-ordered so the
        // emitted header sequence is stable; membership check is
        // still sufficient for this regression.
        let names: Vec<&str> = seen[0].headers.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"Authorization"), "auth header sent");
        assert!(names.contains(&"X-Foo"), "x-foo header sent");
        let auth_value = seen[0]
            .headers
            .iter()
            .find(|(n, _)| n == "Authorization")
            .map_or("", |(_, v)| v.as_str());
        assert_eq!(auth_value, "Bearer xyz");
    }

    #[tokio::test]
    async fn headers_default_null_sends_no_headers() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/n");
                assert(r.status === 200, "status");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].headers.is_empty(), "no headers when omitted");
    }

    #[tokio::test]
    async fn response_to_string_format() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/t");
                const s: string = r.toString();
                assert(s === "Response(200 OK, https://example.test/)", s);
                const erased: unknown = r;
                assert(String(r) === s, String(r));
                assert(String(erased) === s, String(erased));
                assert([r].join() === s, [r].join());
            }
        "#;
        run_with_mock(source, vec![ok_response(200, "")]).await;
    }

    #[tokio::test]
    async fn throw_for_status_no_op_when_ok() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/ok");
                r.throwForStatus();
                assert(r.ok, "still alive");
            }
        "#;
        run_with_mock(source, vec![ok_response(200, "")]).await;
    }

    #[tokio::test]
    async fn throw_for_status_traps_on_4xx() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/bad");
                r.throwForStatus();
            }
        "#;
        let compiled = crate::compile_script(source, "test.subm", crate::FileId(0), &[], &[])
            .expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        let response_404 = HttpResponse {
            status: 404,
            status_text: "Not Found".to_string(),
            headers: vec![],
            body: vec![],
            final_url: "https://example.test/bad".to_string(),
        };
        data.http_client = Arc::new(MockHttpClient::new(vec![response_404]));
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        let err = dispatch_main_async(&mut store, &inst)
            .await
            .expect_err("must trap on throwForStatus");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("404") && msg.contains("Not Found"),
            "expected formatted HTTP error in trap; got: {msg}"
        );
    }

    #[tokio::test]
    async fn request_runtime_verb_passthrough() {
        let source = r#"
            import { request, Response } from "submilli:http";
            function main(): void {
                const r: Response = request("post", "https://example.test/q");
                assert(r.status === 201, "status 201");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(201, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        // Host fn upper-cases the method before storing it on the
        // `HttpRequest`.
        assert_eq!(seen[0].method, "POST");
    }

    #[tokio::test]
    async fn internal_http_setup_failure_bypasses_catch_and_cleans_download() {
        struct BrokenSetup;
        #[async_trait::async_trait]
        impl HttpClient for BrokenSetup {
            async fn send(&self, _: &HttpRequest) -> Result<HttpResponse, HttpError> {
                Err(HttpError::Internal("injected setup failure".into()))
            }
            async fn download(
                &self,
                _: &HttpRequest,
                _: &mut (dyn std::io::Write + Send),
            ) -> Result<DownloadMeta, HttpError> {
                Err(HttpError::Internal("injected setup failure".into()))
            }
        }
        for operation in [
            "get(\"https://example.com/\");",
            "download(\"https://example.com/\", \"/payload\");",
        ] {
            let source = format!(
                r#"
                import {{ get, download }} from "submilli:http";
                function main(): void {{
                    try {{ {operation} }} catch (error) {{ return; }}
                }}
            "#
            );
            let compiled = compile_script(&source, "test.ts", crate::FileId(0), &[], &[]).unwrap();
            let cfg = RuntimeConfig::default();
            let engine = cfg.engine().unwrap();
            let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().unwrap());
            data.http_client = Arc::new(BrokenSetup);
            let mut store = cfg.store(&engine, data).unwrap();
            let module = wasmtime::Module::new(&engine, &compiled.wasm).unwrap();
            let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
            install_runtime_async(&mut linker, &mut store)
                .await
                .unwrap();
            let instance = linker.instantiate_async(&mut store, &module).await.unwrap();
            let error = dispatch_main_async(&mut store, &instance)
                .await
                .unwrap_err();
            assert!(
                format!("{error:?}").contains("injected setup failure"),
                "{error:?}"
            );
            assert_eq!(
                store.data().vfs.dir().unwrap().entries().unwrap().count(),
                0
            );
        }
    }

    #[tokio::test]
    async fn download_into_a_read_only_mount_is_refused_before_any_request() {
        struct CountingClient(std::sync::atomic::AtomicUsize);
        #[async_trait::async_trait]
        impl HttpClient for CountingClient {
            async fn send(&self, _: &HttpRequest) -> Result<HttpResponse, HttpError> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(HttpError::Network("unexpected".into()))
            }
            async fn download(
                &self,
                _: &HttpRequest,
                _: &mut (dyn std::io::Write + Send),
            ) -> Result<DownloadMeta, HttpError> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(HttpError::Network("unexpected".into()))
            }
        }
        let source = r#"
            import { download } from "submilli:http";
            function main(): string {
                let mountPoint = "allowed";
                try { download("https://example.com/", "/rw", { overwrite: true }); }
                catch (e) { mountPoint = String(e).includes("mount point") ? "refused" : String(e); }
                try { download("https://example.com/", "/ro/payload"); }
                catch (e: PermissionDeniedError) { return e.capability + "|" + mountPoint; }
                return "allowed";
            }
        "#;
        let volume = tempfile::tempdir().unwrap();
        let writable = tempfile::tempdir().unwrap();
        let vfs = Vfs::tempdir()
            .unwrap()
            .with_mount(crate::runtime::vfs::MountSpec {
                guest_path: "/ro".into(),
                host: volume.path().to_path_buf(),
                volume: "ro".into(),
                access: crate::runtime::vfs::Access::ReadOnly,
                quota: None,
            })
            .unwrap()
            .with_mount(crate::runtime::vfs::MountSpec {
                guest_path: "/rw".into(),
                host: writable.path().to_path_buf(),
                volume: "rw".into(),
                access: crate::runtime::vfs::Access::ReadWrite,
                quota: None,
            })
            .unwrap();
        let compiled = compile_script(source, "test.ts", crate::FileId(0), &[], &[]).unwrap();
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().unwrap();
        let client = Arc::new(CountingClient(std::sync::atomic::AtomicUsize::new(0)));
        let mut data = StoreData::with_vfs("test-run".into(), vfs);
        data.http_client = client.clone();
        let mut store = cfg.store(&engine, data).unwrap();
        let module = wasmtime::Module::new(&engine, &compiled.wasm).unwrap();
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .unwrap();
        let instance = linker.instantiate_async(&mut store, &module).await.unwrap();
        let value = dispatch_main_async(&mut store, &instance).await.unwrap();
        assert!(
            format!("{value:?}").contains("fs.write|refused"),
            "{value:?}"
        );
        assert_eq!(client.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(std::fs::read_dir(volume.path()).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(writable.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn network_error_traps_with_message() {
        struct FailingClient;
        #[async_trait::async_trait]
        impl HttpClient for FailingClient {
            async fn send(&self, _req: &HttpRequest) -> Result<HttpResponse, HttpError> {
                Err(HttpError::Network("dns: no such host".into()))
            }
            async fn download(
                &self,
                _req: &HttpRequest,
                _writer: &mut (dyn std::io::Write + Send),
            ) -> Result<DownloadMeta, HttpError> {
                Err(HttpError::Network("dns: no such host".into()))
            }
        }
        let source = r#"
            import { get } from "submilli:http";
            function main(): void {
                get("https://example.test/z");
            }
        "#;
        let compiled =
            compile_script(source, "test.subm", crate::FileId(0), &[], &[]).expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        data.http_client = Arc::new(FailingClient);
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        let err = dispatch_main_async(&mut store, &inst)
            .await
            .expect_err("must trap on network error");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("dns: no such host"),
            "expected network error message in trap; got: {msg}"
        );
    }

    #[tokio::test]
    async fn post_with_string_body_defaults_ct() {
        let source = r#"
            import { post, Response } from "submilli:http";
            function main(): void {
                const r: Response = post("https://example.test/p", "hello");
                assert(r.status === 200, "status round-tripped");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].body, b"hello");
        let ct = seen[0]
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str());
        assert_eq!(
            ct,
            Some("text/plain; charset=utf-8"),
            "string body must default Content-Type for string body"
        );
    }

    #[tokio::test]
    async fn post_with_uint8_body_no_ct_default() {
        let source = r#"
            import { post, Response } from "submilli:http";
            function main(): void {
                const r: Response = post(
                    "https://example.test/p",
                    new Uint8Array([1, 2, 3])
                );
                assert(r.status === 200, "status round-tripped");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].body, vec![1u8, 2, 3]);
        let ct_present = seen[0]
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
        assert!(
            !ct_present,
            "binary body must NOT default Content-Type for Uint8Array body; saw headers={:?}",
            seen[0].headers
        );
    }

    #[tokio::test]
    async fn post_user_ct_wins_over_default() {
        let source = r#"
            import { post, Response, Headers } from "submilli:http";
            function main(): void {
                const h: Headers = new Map<string, string>();
                h.set("Content-Type", "application/json");
                const r: Response = post(
                    "https://example.test/p",
                    "{\"k\":1}",
                    h
                );
                assert(r.status === 200, "status round-tripped");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].body, br#"{"k":1}"#);
        let cts: Vec<&str> = seen[0]
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(
            cts,
            vec!["application/json"],
            "user Content-Type must win and not be duplicated"
        );
    }

    #[tokio::test]
    async fn null_body_is_json_and_undefined_body_is_empty() {
        let source = r#"
            import { post, request } from "submilli:http";
            function main(): void {
                post("https://example.test/p", null);
                request("POST", "https://example.test/p", null);
                post("https://example.test/p", undefined);
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, ""); 3]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        for req in seen.iter().take(2) {
            assert_eq!(req.body, b"null");
            let content_types: Vec<&str> = req
                .headers
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .map(|(_, value)| value.as_str())
                .collect();
            assert_eq!(content_types, vec!["application/json"]);
        }
        let absent = &seen[2];
        assert!(absent.body.is_empty());
        assert!(
            !absent
                .headers
                .iter()
                .any(|(name, _)| { name.eq_ignore_ascii_case("content-type") })
        );
    }

    #[tokio::test]
    async fn post_undefined_body_sends_empty() {
        let source = r#"
            import { post, Response } from "submilli:http";
            function main(): void {
                const r: Response = post("https://example.test/p", undefined);
                assert(r.status === 200, "status round-tripped");
                const r2: Response = post("https://example.test/p");
                assert(r2.status === 200, "omitted body round-tripped");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, ""), ok_response(200, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        for req in seen.iter() {
            assert!(
                req.body.is_empty(),
                "undefined body must wire as zero bytes"
            );
            let ct_present = req
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
            assert!(
                !ct_present,
                "undefined body must not trigger CT default; saw headers={:?}",
                req.headers
            );
        }
    }

    #[tokio::test]
    async fn post_lowercase_user_ct_blocks_default() {
        let source = r#"
            import { post, Response, Headers } from "submilli:http";
            function main(): void {
                const h: Headers = new Map<string, string>();
                h.set("content-type", "application/xml");
                const r: Response = post("https://example.test/p", "<x/>", h);
                assert(r.status === 200, "status round-tripped");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let cts: Vec<&str> = seen[0]
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(cts, vec!["application/xml"]);
    }

    #[tokio::test]
    async fn post_object_body_json_ct() {
        let source = r#"
            import { post, Response } from "submilli:http";
            function main(): void {
                const r: Response = post("https://example.test/p", { name: "alice" });
                assert(r.status === 200, "status round-tripped");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].body, br#"{"name":"alice"}"#);
        let ct = seen[0]
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str());
        assert_eq!(
            ct,
            Some("application/json"),
            "object body must default Content-Type to application/json"
        );
    }

    #[tokio::test]
    async fn post_array_body_json_ct() {
        let source = r#"
            import { post, Response } from "submilli:http";
            function main(): void {
                const r: Response = post("https://example.test/p", [1, 2, 3]);
                assert(r.status === 200, "status round-tripped");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].body, b"[1,2,3]");
        let ct = seen[0]
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str());
        assert_eq!(
            ct,
            Some("application/json"),
            "array body must default Content-Type to application/json"
        );
    }

    #[tokio::test]
    async fn every_verb_takes_an_interface_body() {
        let source = r#"
            import { post, put, patch, request } from "submilli:http";
            interface Draft { subject: string; to?: string; tags: string[] }
            function main(): void {
                const draft: Draft = { subject: "s", tags: [] };
                post("https://example.test/p", draft);
                put("https://example.test/p", draft);
                patch("https://example.test/p", draft);
                request("POST", "https://example.test/p", draft);
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, ""); 4]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 4);
        for req in seen.iter() {
            assert_eq!(req.body, br#"{"subject":"s","tags":[]}"#, "{}", req.method);
            assert!(
                req.headers
                    .iter()
                    .any(|(name, value)| name == "content-type" && value == "application/json"),
                "{} must default Content-Type to application/json",
                req.method
            );
        }
    }

    #[tokio::test]
    async fn any_object_is_a_json_body() {
        let cases = [
            ("a class instance", "named", r#"{"name":"ada"}"#),
            ("a readonly array", "names", r#"["a","b"]"#),
            ("a record", "record", r#"{"a":[1,"b",null]}"#),
            ("a union with a string", "either", r#"{"a":1}"#),
            ("a type parameter", "generic", r#"{"a":1}"#),
            (
                "a literal",
                r#"{ items: [], gone: undefined, mixed: [1, "a", { z: [] }] }"#,
                r#"{"items":[],"mixed":[1,"a",{"z":[]}]}"#,
            ),
            ("an empty array", "[]", "[]"),
            (
                "a Map",
                r#"new Map<string, number>([["a", 1]])"#,
                r#"{"a":1}"#,
            ),
        ];
        for (kind, body, expected) in cases {
            let source = format!(
                r#"
                import {{ post }} from "submilli:http";
                interface Named {{ name: string; greet(): string }}
                class Person {{ name: string = "ada"; greet(): string {{ return "hi"; }} }}
                function send<T extends object>(generic: T, either: string | object): void {{
                    const named: Named = new Person();
                    const names: readonly string[] = ["a", "b"];
                    const record: Record<string, unknown> = {{ a: [1, "b", null] }};
                    post("https://example.test/p", {body});
                }}
                function main(): void {{ send({{ a: 1 }}, {{ a: 1 }}); }}
            "#
            );
            let mock = run_with_mock(&source, vec![ok_response(200, "")]).await;
            let seen = mock.seen.lock().unwrap();
            assert_eq!(seen.len(), 1, "{kind}");
            assert_eq!(std::str::from_utf8(&seen[0].body), Ok(expected), "{kind}");
        }
    }

    #[tokio::test]
    async fn a_body_with_no_json_is_a_type_error_and_sends_nothing() {
        let source = r#"
            import { post } from "submilli:http";
            function refusal(body: object): string {
                try {
                    post("https://example.test/p", body);
                } catch (e: TypeError) {
                    return e.message;
                }
                return "sent";
            }
            function main(): void {
                const noText = "a function has no JSON text";
                assert(refusal((): number => 1).includes(noText), "closure");
                assert(refusal(Object.assign((): number => 1, { a: 1 })).includes(noText), "hybrid");
                assert(refusal(Number).includes(noText), "constructor");
                assert(refusal(new Set<number>([1])).includes("no JSON representation"), "Set");
            }
        "#;
        let mock = run_with_mock(source, Vec::new()).await;
        assert!(mock.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_object_body_user_ct_wins() {
        let source = r#"
            import { post, Response, Headers } from "submilli:http";
            function main(): void {
                const h: Headers = new Map<string, string>();
                h.set("Content-Type", "application/vnd.custom");
                const r: Response = post("https://example.test/p", { name: "alice" }, h);
                assert(r.status === 200, "status round-tripped");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].body, br#"{"name":"alice"}"#);
        let cts: Vec<&str> = seen[0]
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(
            cts,
            vec!["application/vnd.custom"],
            "user Content-Type must win over the application/json default"
        );
    }

    #[tokio::test]
    async fn request_form_with_body() {
        let source = r#"
            import { request, Response } from "submilli:http";
            function main(): void {
                const r: Response = request("POST", "https://example.test/p", "abc");
                assert(r.status === 200, "status round-tripped");
            }
        "#;
        let mock = run_with_mock(source, vec![ok_response(200, "")]).await;
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].body, b"abc");
    }

    async fn run_download_with_mock(
        source: &str,
        scripted: Vec<HttpResponse>,
        security: Option<Arc<dyn SecurityCheck>>,
        vfs_root: &std::path::Path,
    ) -> (Arc<MockHttpClient>, Result<(), String>) {
        let mock = Arc::new(MockHttpClient::new(scripted));
        let res = run_download_with_client(source, mock.clone(), security, vfs_root).await;
        (mock, res)
    }

    async fn run_download_with_client(
        source: &str,
        client: Arc<dyn HttpClient>,
        security: Option<Arc<dyn SecurityCheck>>,
        vfs_root: &std::path::Path,
    ) -> Result<(), String> {
        run_download_measured(source, client, security, vfs_root)
            .await
            .0
    }

    async fn run_download_measured(
        source: &str,
        client: Arc<dyn HttpClient>,
        security: Option<Arc<dyn SecurityCheck>>,
        vfs_root: &std::path::Path,
    ) -> (Result<(), String>, u64) {
        run_download_measured_at(source, client, security, vfs_root, "/").await
    }

    async fn run_download_at(
        source: &str,
        client: Arc<dyn HttpClient>,
        security: Option<Arc<dyn SecurityCheck>>,
        vfs_root: &std::path::Path,
        cwd: &str,
    ) -> Result<(), String> {
        run_download_measured_at(source, client, security, vfs_root, cwd)
            .await
            .0
    }

    async fn run_download_measured_at(
        source: &str,
        client: Arc<dyn HttpClient>,
        security: Option<Arc<dyn SecurityCheck>>,
        vfs_root: &std::path::Path,
        cwd: &str,
    ) -> (Result<(), String>, u64) {
        let compiled =
            compile_script(source, "test.subm", crate::FileId(0), &[], &[]).expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let vfs = Vfs::external(vfs_root.to_path_buf())
            .expect("external vfs")
            .with_cwd(cwd)
            .expect("cwd");
        let mut data = StoreData::with_vfs("test-run".into(), vfs);
        data.http_client = client;
        if let Some(sec) = security {
            data.security_check = sec;
        }
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        let result = dispatch_main_async(&mut store, &inst)
            .await
            .map(|_| ())
            .map_err(|e| format!("{e:?}"));
        (result, store.data().host_fuel)
    }

    #[test]
    fn download_options_cannot_exceed_operator_limits() {
        for value in [-1.0, 0.5, f64::NAN, f64::INFINITY, 129.0] {
            assert!(super::download_limit(value, 0, 128, "maxBytes").is_err());
        }
        let inf_err = super::download_limit(f64::INFINITY, 0, 128, "maxBytes")
            .unwrap_err()
            .to_string();
        assert!(!inf_err.contains("use a smaller value"), "{inf_err}");
        assert_eq!(super::download_limit(0.0, 0, 128, "maxBytes").unwrap(), 0);
        assert_eq!(super::download_limit(0.0, 0, 0, "maxBytes").unwrap(), 0);
        assert!(super::download_limit(1.0, 0, 0, "maxBytes").is_err());
        assert_eq!(
            super::download_limit(128.0, 0, 128, "maxBytes").unwrap(),
            128
        );
        // Ceilings above 2^53 whose `as f64` rounds up must still reject the rounded-up value.
        let unrepresentable_ceiling = (1u64 << 53) + 3;
        assert!(
            super::download_limit(
                unrepresentable_ceiling as f64,
                0,
                unrepresentable_ceiling,
                "maxBytes"
            )
            .is_err()
        );
        assert!(super::download_limit(2.0_f64.powi(64), 0, u64::MAX, "maxBytes").is_err());
        assert!(super::download_limit(0.0, 1, 128, "timeout").is_err());
        assert_eq!(super::download_limit(1.0, 1, 128, "timeout").unwrap(), 1);
    }

    #[tokio::test]
    async fn download_over_limit_options_throw_before_request() {
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                let caught = 0;
                try { download("https://example.test/f", "/out", {maxBytes: 524288001}); }
                catch (e: RangeError) { caught += 1; }
                try { download("https://example.test/f", "/out", {timeout: 60001}); }
                catch (e: RangeError) { caught += 1; }
                assert(caught === 2);
            }
        "#;
        let root = tempfile::tempdir().unwrap();
        let (mock, result) = run_download_with_mock(source, vec![], None, root.path()).await;
        result.unwrap();
        assert!(mock.seen.lock().unwrap().is_empty());
        assert!(dir_is_empty(root.path()));
    }

    struct CwdPolicy;
    impl SecurityCheck for CwdPolicy {
        fn check(&self, _: &str, _: &str, _: &serde_json::Value) -> CheckOutcome {
            CheckOutcome::Deny {
                rule: None,
                reason: "missing cwd".into(),
            }
        }
        fn check_with_cwd(
            &self,
            _: &str,
            capability: &str,
            context: &serde_json::Value,
            cwd: &str,
        ) -> CheckOutcome {
            let field = if capability == "http.download" {
                "vfs_path"
            } else {
                "path"
            };
            let path = context
                .get(field)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if crate::runtime::fs::guest_normalize(cwd, path)
                .is_ok_and(|path| path == "/notes/out.bin")
            {
                CheckOutcome::Allow { rule: None }
            } else {
                CheckOutcome::Deny {
                    rule: None,
                    reason: "outside notes".into(),
                }
            }
        }
    }
    #[tokio::test]
    async fn download_uses_cwd_for_policy_and_io() {
        let tmp = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockHttpClient::new(vec![ok_response(200, "hello")]));
        run_download_at(r#"import { download } from "submilli:http"; function main(): void { download("https://example.test/file", "out.bin"); }"#,
            mock, Some(Arc::new(CwdPolicy)), tmp.path(), "/notes").await.unwrap();
        assert_eq!(
            std::fs::read(tmp.path().join("notes/out.bin")).unwrap(),
            b"hello"
        );
        assert!(!tmp.path().join("out.bin").exists());
    }

    #[tokio::test]
    async fn download_basic_writes_file_and_returns_meta() {
        let source = r#"
            import { download, DownloadResult } from "submilli:http";
            function main(): void {
                const r: DownloadResult = download(
                    "https://example.test/file.bin",
                    "/out.bin"
                );
                assert(r.status === 200, "status 200");
                assert(r.bytesWritten === 5, "wrote 5 bytes");
                assert(r.path === "/out.bin", "path echoed");
                assert(r.contentType === "text/plain", "content type extracted");
            }
        "#;
        let tmp = tempfile::tempdir().expect("tempdir");
        let (mock, res) =
            run_download_with_mock(source, vec![ok_response(200, "hello")], None, tmp.path()).await;
        res.expect("main ran");
        let on_disk = std::fs::read(tmp.path().join("out.bin")).expect("file written");
        assert_eq!(on_disk, b"hello");
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].url, "https://example.test/file.bin");
    }

    #[tokio::test]
    async fn download_refuses_when_file_exists_default() {
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "/exists.bin");
            }
        "#;
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let vfs = Vfs::tempdir().expect("tempdir");
        std::fs::write(vfs.root().join("exists.bin"), b"old").expect("seed");
        let mut data = StoreData::with_vfs("test-run".into(), vfs);
        let mock = Arc::new(MockHttpClient::new(vec![ok_response(200, "hello")]));
        data.http_client = mock;
        let compiled =
            compile_script(source, "test.subm", crate::FileId(0), &[], &[]).expect("compile");
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        let err = dispatch_main_async(&mut store, &inst)
            .await
            .expect_err("must trap on existing file");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("file exists"),
            "expected file-exists trap; got: {msg}"
        );
        assert!(
            msg.contains("overwrite: true"),
            "expected actionable hint; got: {msg}"
        );
    }

    #[tokio::test]
    async fn download_overwrites_when_true() {
        let source = r#"
            import { download, DownloadResult } from "submilli:http";
            function main(): void {
                const r: DownloadResult = download(
                    "https://example.test/f",
                    "/exists.bin",
                    { overwrite: true }
                );
                assert(r.bytesWritten === 3, "wrote 3 bytes");
            }
        "#;
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let vfs = Vfs::tempdir().expect("tempdir");
        std::fs::write(vfs.root().join("exists.bin"), b"old").expect("seed");
        let vfs_root = vfs.root().to_path_buf();
        let mut data = StoreData::with_vfs("test-run".into(), vfs);
        let mock = Arc::new(MockHttpClient::new(vec![ok_response(200, "new")]));
        data.http_client = mock;
        let compiled =
            compile_script(source, "test.subm", crate::FileId(0), &[], &[]).expect("compile");
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        dispatch_main_async(&mut store, &inst)
            .await
            .expect("main ran");
        let on_disk = std::fs::read(vfs_root.join("exists.bin")).expect("file written");
        assert_eq!(on_disk, b"new", "overwritten with new bytes");
    }

    #[tokio::test]
    async fn download_too_large_traps() {
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download(
                    "https://example.test/f",
                    "/big.bin",
                    { maxBytes: 3 }
                );
            }
        "#;
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_mock, res) =
            run_download_with_mock(source, vec![ok_response(200, "hello")], None, tmp.path()).await;
        let err = res.expect_err("must trap on too-large");
        assert!(
            err.contains("too large") || err.contains("limit"),
            "expected too-large trap; got: {err}"
        );
        assert!(
            !tmp.path().join("big.bin").exists(),
            "no final file should be written when capped",
        );
        // Best-effort cleanup on error removes .tmp siblings too.
        let stragglers: Vec<_> = std::fs::read_dir(tmp.path())
            .expect("readdir")
            .filter_map(std::result::Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            stragglers.is_empty(),
            "expected no .tmp leftovers, got: {:?}",
            stragglers
                .iter()
                .map(std::fs::DirEntry::file_name)
                .collect::<Vec<_>>(),
        );
    }

    #[tokio::test]
    async fn download_headers_threaded() {
        let source = r#"
            import { download, Headers } from "submilli:http";
            function main(): void {
                const h: Headers = new Map<string, string>();
                h.set("Authorization", "Bearer xyz");
                download("https://example.test/f", "/out.bin", { headers: h });
            }
        "#;
        let tmp = tempfile::tempdir().expect("tempdir");
        let (mock, res) =
            run_download_with_mock(source, vec![ok_response(200, "")], None, tmp.path()).await;
        res.expect("main ran");
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let auth = seen[0]
            .headers
            .iter()
            .find(|(n, _)| n == "Authorization")
            .map(|(_, v)| v.as_str());
        assert_eq!(auth, Some("Bearer xyz"));
    }

    #[tokio::test]
    async fn download_deny_http_traps() {
        struct DenyHttpDownload;
        impl SecurityCheck for DenyHttpDownload {
            fn check(
                &self,
                _caller: &str,
                capability: &str,
                _context: &serde_json::Value,
            ) -> CheckOutcome {
                if capability == "http.download" {
                    CheckOutcome::Deny {
                        rule: None,
                        reason: "denied http.download in test".into(),
                    }
                } else {
                    CheckOutcome::Allow { rule: None }
                }
            }
        }
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "/out.bin");
            }
        "#;
        let tmp = tempfile::tempdir().expect("tempdir");
        let (mock, res) = run_download_with_mock(
            source,
            vec![ok_response(200, "hello")],
            Some(Arc::new(DenyHttpDownload)),
            tmp.path(),
        )
        .await;
        let err = res.expect_err("must trap on deny");
        assert!(err.contains("permission denied"), "got: {err}");
        assert!(err.contains("http.download"), "got: {err}");
        assert!(err.contains("caller=main"), "got: {err}");
        assert!(
            mock.seen.lock().unwrap().is_empty(),
            "http_client.send should not have been invoked"
        );
    }

    #[tokio::test]
    async fn download_deny_fs_write_traps() {
        struct DenyFsWrite;
        impl SecurityCheck for DenyFsWrite {
            fn check(
                &self,
                _caller: &str,
                capability: &str,
                _context: &serde_json::Value,
            ) -> CheckOutcome {
                if capability == "fs.write" {
                    CheckOutcome::Deny {
                        rule: None,
                        reason: "denied fs.write in test".into(),
                    }
                } else {
                    CheckOutcome::Allow { rule: None }
                }
            }
        }
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "/out.bin");
            }
        "#;
        let tmp = tempfile::tempdir().expect("tempdir");
        let (mock, res) = run_download_with_mock(
            source,
            vec![ok_response(200, "hello")],
            Some(Arc::new(DenyFsWrite)),
            tmp.path(),
        )
        .await;
        let err = res.expect_err("must trap on deny");
        assert!(err.contains("permission denied"), "got: {err}");
        assert!(err.contains("fs.write"), "got: {err}");
        assert!(
            mock.seen.lock().unwrap().is_empty(),
            "fs.write check must run before transport"
        );
    }

    #[tokio::test]
    async fn download_path_escape_traps() {
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "../etc/passwd");
            }
        "#;
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_mock, res) =
            run_download_with_mock(source, vec![ok_response(200, "x")], None, tmp.path()).await;
        let err = res.expect_err("must trap on path escape");
        assert!(
            err.contains("path escapes the VFS root"),
            "expected sandbox-escape trap; got: {err}"
        );
    }

    /// A VFS root plus a sibling directory outside it, so a test can assert that
    /// nothing leaked past the boundary.
    fn root_and_outside() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let td = tempfile::tempdir().expect("tempdir");
        let root = td.path().join("root");
        let outside = td.path().join("outside");
        std::fs::create_dir(&root).expect("mkdir root");
        std::fs::create_dir(&outside).expect("mkdir outside");
        (td, root, outside)
    }

    fn dir_is_empty(dir: &std::path::Path) -> bool {
        std::fs::read_dir(dir).expect("readdir").next().is_none()
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn download_under_an_escaping_link_refuses() {
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "/link/authorized_keys");
            }
        "#;
        let (_td, root, outside) = root_and_outside();
        std::os::unix::fs::symlink(&outside, root.join("link")).expect("symlink");
        let (_mock, res) =
            run_download_with_mock(source, vec![ok_response(200, "pwned")], None, &root).await;
        let err = res.expect_err("must refuse a destination behind an escaping link");
        assert!(
            err.contains("path escapes the VFS root"),
            "expected the escape diagnostic; got: {err}"
        );
        assert!(
            dir_is_empty(&outside),
            "nothing may be written outside the VFS root",
        );
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn download_under_an_escaping_link_refuses_even_with_overwrite() {
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download(
                    "https://example.test/f",
                    "/link/authorized_keys",
                    { overwrite: true }
                );
            }
        "#;
        let (_td, root, outside) = root_and_outside();
        std::os::unix::fs::symlink(&outside, root.join("link")).expect("symlink");
        std::fs::write(outside.join("authorized_keys"), b"original").expect("seed");
        let (_mock, res) =
            run_download_with_mock(source, vec![ok_response(200, "pwned")], None, &root).await;
        let err = res.expect_err("overwrite must not license an escape");
        assert!(
            err.contains("path escapes the VFS root"),
            "expected the escape diagnostic; got: {err}"
        );
        assert_eq!(
            std::fs::read(outside.join("authorized_keys")).expect("still there"),
            b"original",
            "the host file must be untouched",
        );
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn download_through_an_internal_relative_link_succeeds() {
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "/inner/out.bin");
            }
        "#;
        let (_td, root, _outside) = root_and_outside();
        std::fs::create_dir(root.join("real")).expect("mkdir real");
        std::os::unix::fs::symlink("./real", root.join("inner")).expect("symlink");
        let (_mock, res) =
            run_download_with_mock(source, vec![ok_response(200, "hello")], None, &root).await;
        res.expect("a relative link staying inside the root is traversable");
        assert_eq!(
            std::fs::read(root.join("real/out.bin")).expect("file written"),
            b"hello",
        );
    }

    /// Policy is evaluated before any filesystem work, so a denied download reports the
    /// denial rather than whatever the path would have done.
    #[tokio::test]
    async fn download_denial_precedes_path_resolution() {
        struct DenyFsWrite;
        impl SecurityCheck for DenyFsWrite {
            fn check(
                &self,
                _caller: &str,
                capability: &str,
                _context: &serde_json::Value,
            ) -> CheckOutcome {
                if capability == "fs.write" {
                    CheckOutcome::Deny {
                        rule: None,
                        reason: "denied fs.write in test".into(),
                    }
                } else {
                    CheckOutcome::Allow { rule: None }
                }
            }
        }
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "../etc/passwd");
            }
        "#;
        let (_td, root, _outside) = root_and_outside();
        let (_mock, res) = run_download_with_mock(
            source,
            vec![ok_response(200, "x")],
            Some(Arc::new(DenyFsWrite)),
            &root,
        )
        .await;
        let err = res.expect_err("must trap");
        assert!(
            err.contains("permission denied") && err.contains("fs.write"),
            "policy must be consulted before the path is resolved; got: {err}"
        );
        assert!(
            !err.contains("path escapes the VFS root"),
            "resolution must not preempt the denial; got: {err}"
        );
    }

    #[tokio::test]
    async fn download_missing_parent_reports_not_found_not_escape() {
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "/nope/out.bin");
            }
        "#;
        let (_td, root, _outside) = root_and_outside();
        let (_mock, res) =
            run_download_with_mock(source, vec![ok_response(200, "hello")], None, &root).await;
        let err = res.expect_err("must trap on a missing parent");
        assert!(
            err.contains("parent directory does not exist"),
            "a missing parent must not read as an escape; got: {err}"
        );
        assert!(
            !err.contains("path escapes the VFS root"),
            "a missing parent must not read as an escape; got: {err}"
        );
    }

    /// The commit goes through the handle the destination resolved against, so a link
    /// swapped over the parent while the body streams cannot redirect it.
    #[tokio::test]
    #[cfg(unix)]
    async fn download_commit_refuses_when_the_parent_is_swapped_mid_transfer() {
        struct SwapDuringTransfer {
            parent: std::path::PathBuf,
            outside: std::path::PathBuf,
        }
        #[async_trait::async_trait]
        impl HttpClient for SwapDuringTransfer {
            async fn send(&self, _req: &HttpRequest) -> Result<HttpResponse, HttpError> {
                Err(HttpError::Other("send unused".into()))
            }
            async fn download(
                &self,
                _req: &HttpRequest,
                writer: &mut (dyn std::io::Write + Send),
            ) -> Result<DownloadMeta, HttpError> {
                writer.write_all(b"payload").expect("write body");
                std::fs::remove_dir_all(&self.parent).expect("drop the real parent");
                std::os::unix::fs::symlink(&self.outside, &self.parent).expect("swap in a link");
                Ok(DownloadMeta {
                    status: 200,
                    status_text: "OK".to_string(),
                    headers: Vec::new(),
                    final_url: "https://example.test/f".to_string(),
                    bytes_written: 7,
                })
            }
        }
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "/a/b/out.bin");
            }
        "#;
        let (_td, root, outside) = root_and_outside();
        std::fs::create_dir_all(root.join("a/b")).expect("mkdir a/b");
        let client = Arc::new(SwapDuringTransfer {
            parent: root.join("a/b"),
            outside: outside.clone(),
        });
        let res = run_download_with_client(source, client, None, &root).await;
        let err = res.expect_err("the commit must refuse");
        assert!(
            err.contains("path escapes the VFS root"),
            "expected the escape diagnostic at commit; got: {err}"
        );
        assert!(
            dir_is_empty(&outside),
            "the swapped-in link must not receive the download",
        );
    }

    #[tokio::test]
    async fn failed_download_settles_received_bytes() {
        struct PartialTransfer(usize);
        #[async_trait::async_trait]
        impl HttpClient for PartialTransfer {
            async fn send(&self, _: &HttpRequest) -> Result<HttpResponse, HttpError> {
                Err(HttpError::Other("unused".into()))
            }
            async fn download(
                &self,
                _: &HttpRequest,
                writer: &mut (dyn std::io::Write + Send),
            ) -> Result<DownloadMeta, HttpError> {
                writer.write_all(&vec![b'x'; self.0]).unwrap();
                Err(HttpError::Network("interrupted".into()))
            }
        }
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                try { download("https://example.test/f", "/out.bin"); }
                catch (e: Error) { assert(e.message.includes("interrupted")); }
            }
        "#;
        let root = tempfile::tempdir().unwrap();
        let mut costs = Vec::new();
        for n in [0, 128, 256] {
            let (result, fuel) =
                run_download_measured(source, Arc::new(PartialTransfer(n)), None, root.path())
                    .await;
            result.unwrap();
            assert!(dir_is_empty(root.path()));
            costs.push(fuel);
        }
        assert_eq!(costs[1] - costs[0], 2 * super::fuel::IO.cost(128));
        assert_eq!(costs[2] - costs[0], 2 * super::fuel::IO.cost(256));
    }

    #[tokio::test]
    async fn failed_download_leaves_nothing_outside_the_root() {
        struct FailingTransfer;
        #[async_trait::async_trait]
        impl HttpClient for FailingTransfer {
            async fn send(&self, _req: &HttpRequest) -> Result<HttpResponse, HttpError> {
                Err(HttpError::Network("dns: no such host".into()))
            }
            async fn download(
                &self,
                _req: &HttpRequest,
                _writer: &mut (dyn std::io::Write + Send),
            ) -> Result<DownloadMeta, HttpError> {
                Err(HttpError::Network("dns: no such host".into()))
            }
        }
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "/out.bin");
            }
        "#;
        let (_td, root, _outside) = root_and_outside();
        let res = run_download_with_client(source, Arc::new(FailingTransfer), None, &root).await;
        assert!(res.is_err(), "must trap on transport failure");
        // The destination is inside the root, so an assertion about the *outside* directory
        // would hold no matter what the code did. The root is where a straggler can actually
        // appear, and it is what this test is for.
        assert!(
            dir_is_empty(&root),
            "a failed transfer must leave no temp file behind",
        );
    }

    #[tokio::test]
    async fn download_decompress_gzip() {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(b"hello gzipped").expect("encode");
        let gz_bytes = encoder.finish().expect("finish");

        let source = r#"
            import { download, DownloadResult } from "submilli:http";
            function main(): void {
                const r: DownloadResult = download(
                    "https://example.test/data.txt.gz",
                    "/out.txt",
                    { decompress: true }
                );
                assert(r.bytesWritten === 13, "decompressed length");
            }
        "#;
        let response = HttpResponse {
            status: 200,
            status_text: "OK".into(),
            headers: vec![
                ("content-encoding".into(), "gzip".into()),
                ("content-type".into(), "text/plain".into()),
            ],
            body: gz_bytes,
            final_url: "https://example.test/data.txt.gz".into(),
        };
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_mock, res) = run_download_with_mock(source, vec![response], None, tmp.path()).await;
        res.expect("main ran");
        let on_disk = std::fs::read(tmp.path().join("out.txt")).expect("file written");
        assert_eq!(on_disk, b"hello gzipped");
    }

    // If `download` buffered via `send`, this test would never terminate — guards the streaming contract.
    #[tokio::test]
    async fn download_infinite_body_caps_without_buffering() {
        struct InfiniteReader;
        impl std::io::Read for InfiniteReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                buf.fill(b'a');
                Ok(buf.len())
            }
        }

        struct StreamingClient;
        #[async_trait::async_trait]
        impl HttpClient for StreamingClient {
            async fn send(&self, _req: &HttpRequest) -> Result<HttpResponse, HttpError> {
                panic!("download must NOT fall back to send")
            }
            async fn download(
                &self,
                req: &HttpRequest,
                writer: &mut (dyn std::io::Write + Send),
            ) -> Result<DownloadMeta, HttpError> {
                let bytes_written = stream_to_writer(
                    InfiniteReader,
                    writer,
                    super::transport::Decompression::None,
                    req.max_response_size,
                )?;
                Ok(DownloadMeta {
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![],
                    final_url: req.url.clone(),
                    bytes_written,
                })
            }
        }

        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download(
                    "https://example.test/infinite",
                    "/never.bin",
                    { maxBytes: 1024 }
                );
            }
        "#;
        let compiled =
            compile_script(source, "test.subm", crate::FileId(0), &[], &[]).expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let tmp = tempfile::tempdir().expect("tempdir");
        let vfs = Vfs::external(tmp.path().to_path_buf()).expect("external vfs");
        let mut data = StoreData::with_vfs("test-run".into(), vfs);
        data.http_client = Arc::new(StreamingClient);
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        let err = dispatch_main_async(&mut store, &inst)
            .await
            .expect_err("must trap on infinite-body cap");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("too large") || msg.contains("limit"),
            "expected too-large trap; got: {msg}"
        );
        assert!(
            !tmp.path().join("never.bin").exists(),
            "no final file should land when cap aborts the stream",
        );
    }

    // Security check order: http.download fires before fs.write.
    #[tokio::test]
    async fn download_from_a_script_is_attributed_to_main() {
        let recording = Arc::new(RecordingCheck {
            seen: Mutex::new(Vec::new()),
        });
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "/out.bin");
            }
        "#;
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_mock, res) = run_download_with_mock(
            source,
            vec![ok_response(200, "")],
            Some(recording.clone()),
            tmp.path(),
        )
        .await;
        res.expect("main ran");
        let seen = recording.seen.lock().unwrap().clone();
        let download_caps: Vec<&str> = seen
            .iter()
            .map(|(_, c)| c.as_str())
            .filter(|c| *c == "http.download" || *c == "fs.write")
            .collect();
        assert_eq!(
            download_caps,
            vec!["http.download", "fs.write"],
            "expected http.download then fs.write in order; got: {download_caps:?}"
        );
        for (caller, capability) in &seen {
            assert_eq!(
                caller, "main",
                "expected caller=main for {capability}; got {caller}"
            );
        }
    }

    fn json_response(body: &str) -> HttpResponse {
        HttpResponse {
            status: 200,
            status_text: "OK".to_string(),
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: body.as_bytes().to_vec(),
            final_url: "https://example.test/json".to_string(),
        }
    }

    #[tokio::test]
    async fn response_json_checks_the_body_against_its_type_argument() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/json");
                const o = r.json<{ k: string }>();
                assert(o.k === "v", "parsed and checked json field");
            }
        "#;
        run_with_mock(source, vec![json_response(r#"{"k":"v"}"#)]).await;
    }

    #[tokio::test]
    async fn response_json_decodes_temporal_values() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function read<T>(r: Response | null): T | undefined { return r?.json<T>(); }
            function main(): void {
                assert(read<Temporal.Instant>(null) === undefined, "skip decoder");
                const r = get("https://example.test/json");
                const direct = r.json<Temporal.Instant>();
                const contextual: Temporal.Instant = r.json();
                const chained = read<Temporal.Instant>(r);
                assert(direct.toString() === "2026-10-15T06:00:00Z", "direct decoder");
                assert(contextual.equals(direct), "contextual decoder");
                assert(chained !== undefined && chained.equals(direct), "chain decoder");
                assert(r.json<unknown>() === "2026-10-15T06:00:00Z", "unknown stays JSON");
                try {
                    r.json<Response>();
                    assert(false, "JSON cannot manufacture a response");
                } catch (e: TypeError) {
                    assert(e.message.includes("does not match"), e.message);
                }
            }
        "#;
        run_with_mock(source, vec![json_response(r#""2026-10-15T06:00:00Z""#)]).await;
    }

    #[tokio::test]
    async fn response_json_optional_chain_preserves_decoder_errors() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function read(r: Response | null): Temporal.Instant | undefined {
                return r?.json<Temporal.Instant>();
            }
            function main(): void {
                assert(read(null) === undefined, "no decode on missing receiver");
                const r = get("https://example.test/json");
                let rejected = false;
                try { read(r); } catch (e) { rejected = e instanceof RangeError; }
                assert(rejected, "decoder RangeError remains catchable");
            }
        "#;
        run_with_mock(source, vec![json_response(r#""not-an-instant""#)]).await;
    }

    #[tokio::test]
    async fn response_json_optional_chain_checks_and_short_circuits() {
        let source = r#"
            import { get, Response } from "submilli:http";
            type User = { k: string };
            function read(r: Response | null | undefined): User | undefined {
                return r?.json<User>();
            }
            function contextual(r: Response | null): User | undefined {
                const value: User | undefined = r?.json();
                return value;
            }
            function generic<T>(r: Response | null): T | undefined {
                return r?.json<T>();
            }
            function bare(r: Response | null): unknown { return r?.json(); }
            function main(): void {
                assert(read(null) === undefined, "null short circuits");
                assert(read(undefined) === undefined, "undefined short circuits");
                const r = get("https://example.test/json");
                assert(read(r)?.k === "v", "explicit type argument");
                assert(contextual(r)?.k === "v", "contextual type argument");
                assert(generic<User>(r)?.k === "v", "forwarded type argument");
                assert(bare(r) !== undefined, "unchecked call");
                try {
                    generic<{ k: number }>(r);
                    assert(false, "mismatch must throw");
                } catch (e: TypeError) {
                    assert(e.message.length > 0, "checked mismatch");
                }
            }
        "#;
        run_with_mock(source, vec![json_response(r#"{"k":"v"}"#)]).await;
    }

    #[tokio::test]
    async fn response_json_takes_its_type_from_the_expected_type() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/json");
                const o: { k: string } = r.json();
                assert(o.k === "v", "checked through the expected type");
                try {
                    const n: { k: number } = r.json();
                    assert(false, "a mismatch must throw");
                } catch (e: TypeError) {
                    assert(
                        e.message === "JSON value does not match { k: number }",
                        e.message
                    );
                }
            }
        "#;
        run_with_mock(source, vec![json_response(r#"{"k":"v"}"#)]).await;
    }

    #[tokio::test]
    async fn response_json_of_a_body_that_is_not_json_is_a_syntax_error() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/json");
                try {
                    r.json<{ k: string }>();
                    assert(false, "a non-JSON body must throw");
                } catch (e: SyntaxError) {
                    assert(e.message.startsWith("r.json(): cannot parse the body: "), e.message);
                }
            }
        "#;
        run_with_mock(source, vec![json_response("not json")]).await;
    }

    /// A failed status does not bypass descriptor validation.
    #[tokio::test]
    async fn a_mismatched_error_body_uses_the_shared_decoder_error() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/json");
                try {
                    r.json<{ id: string; name: string }>();
                    assert(false, "a mismatch must throw");
                } catch (e: TypeError) {
                    assert(
                        e.message === "JSON value does not match { id: string; name: string }",
                        e.message
                    );
                }
            }
        "#;
        let mut response = json_response(r#"{"error":"not found"}"#);
        response.status = 404;
        response.status_text = "Not Found".to_string();
        run_with_mock(source, vec![response]).await;
    }

    /// A program that reads a failed response's error document on purpose
    /// gets it when it matches; a mismatched type uses the shared error.
    #[tokio::test]
    async fn a_failed_response_body_reads_when_it_matches() {
        let source = r#"
            import { get, Response } from "submilli:http";
            interface ApiError { error: string; }
            function main(): void {
                const r: Response = get("https://example.test/json");
                assert(!r.ok, "the mock answers 404");
                const e = r.json<ApiError>();
                assert(e.error === "not found", e.error);
                try {
                    r.json<number>();
                    assert(false, "a mismatch must throw");
                } catch (n: TypeError) {
                    assert(
                        n.message === "JSON value does not match number",
                        n.message
                    );
                }
            }
        "#;
        let mut response = json_response(r#"{"error":"not found"}"#);
        response.status = 404;
        response.status_text = "Not Found".to_string();
        run_with_mock(source, vec![response]).await;
    }

    /// A gateway's HTML error page isn't JSON: the parse failure names the
    /// status too.
    #[tokio::test]
    async fn an_unparsable_error_body_names_the_status() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/json");
                try {
                    r.json<{ id: string }>();
                    assert(false, "an HTML body must not parse");
                } catch (e: SyntaxError) {
                    assert(
                        e.message.startsWith("r.json() on a 502 response (if you expected a success body, check `r.ok` first): cannot parse the body: "),
                        e.message
                    );
                }
            }
        "#;
        let mut response = json_response("<html>Bad Gateway</html>");
        response.status = 502;
        response.status_text = "Bad Gateway".to_string();
        run_with_mock(source, vec![response]).await;
    }

    /// SUB-2084: a mismatch names the type, never a key the server chose,
    /// so remote content does not reach an error message.
    #[tokio::test]
    async fn a_mismatched_response_json_never_names_a_key_of_the_body() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/json");
                try {
                    r.json<Record<string, number>>();
                    assert(false, "a mismatch must throw");
                } catch (e: TypeError) {
                    assert(!e.message.includes("sk-live"), e.message);
                    assert(
                        e.message === "JSON value does not match { [key: string]: number }",
                        e.message
                    );
                }
            }
        "#;
        run_with_mock(source, vec![json_response(r#"{"sk-live-SECRET":"high"}"#)]).await;
    }

    /// A number past the `number` range is a `RangeError`, a primitive `T`
    /// travels through the erased slot, and the expected type of a `return`
    /// or an argument supplies `T` too.
    #[tokio::test]
    async fn response_json_reads_primitives_and_takes_t_from_returns_and_arguments() {
        let source = r#"
            import { get, Response } from "submilli:http";
            interface Pair { k: string }
            function read(r: Response): Pair { return r.json(); }
            function show(p: Pair): string { return p.k; }
            function main(): void {
                const r: Response = get("https://example.test/json");
                assert(read(r).k === "v", "return position");
                assert(show(r.json()) === "v", "argument position");
                const n = get("https://example.test/n").json<number>();
                assert(n === 7, "a primitive T");
                const big = get("https://example.test/big").json<number>();
                assert(big === Infinity, "an out-of-range number reads as Infinity");
            }
        "#;
        run_with_mock(
            source,
            vec![
                json_response(r#"{"k":"v"}"#),
                json_response("7"),
                json_response("1e400"),
            ],
        )
        .await;
    }

    /// A generic class's `T` comes from its instance context, not a call's
    /// type arguments, and forwards into `r.json<T>()` all the same.
    #[tokio::test]
    async fn a_generic_class_forwards_its_type_to_response_json() {
        let source = r#"
            import { get, Response } from "submilli:http";
            class Loader<T> { load(r: Response): T { return r.json<T>(); } }
            function main(): void {
                const r: Response = get("https://example.test/json");
                const o = new Loader<{ k: string }>().load(r);
                assert(o.k === "v", "class-forwarded type checked");
                try {
                    new Loader<number>().load(r);
                    assert(false, "a mismatch must throw");
                } catch (e: TypeError) {
                    assert(e.message === "JSON value does not match number", e.message);
                }
            }
        "#;
        run_with_mock(source, vec![json_response(r#"{"k":"v"}"#)]).await;
    }

    #[tokio::test]
    async fn a_generic_forwards_its_type_to_response_json() {
        let source = r#"
            import { get, Response } from "submilli:http";
            function load<T>(r: Response): T { return r.json<T>(); }
            function main(): void {
                const r: Response = get("https://example.test/json");
                const o = load<{ k: string }>(r);
                assert(o.k === "v", "forwarded type checked");
                try {
                    load<number[]>(r);
                    assert(false, "a forwarded mismatch must throw");
                } catch (e: TypeError) {
                    assert(e.message === "JSON value does not match number[]", e.message);
                }
            }
        "#;
        run_with_mock(source, vec![json_response(r#"{"k":"v"}"#)]).await;
    }

    #[tokio::test]
    async fn response_json_as_cast() {
        // A bare `r.json()` returns `unknown`; `as T` performs normal runtime validation.
        let source = r#"
            import { get, Response } from "submilli:http";
            function main(): void {
                const r: Response = get("https://example.test/json");
                const o = r.json() as { k: string };
                assert(o.k === "v", "parsed via `r.json() as T`");
            }
        "#;
        run_with_mock(source, vec![json_response(r#"{"k":"v"}"#)]).await;
    }

    // SUB-386: member access on a library-typed value must resolve without the
    // user also importing the interface name. These import only `get` and never
    // name `Response` — the type flows entirely from the return type.

    #[tokio::test]
    async fn importless_response_property_access() {
        let source = r#"
            import { get } from "submilli:http";
            function main(): void {
                const r = get("https://example.test/u");
                assert(r.status === 200, "status is 200");
                assert(r.body === "hello", "body decoded");
                assert(r.ok, "ok for 2xx");
            }
        "#;
        run_with_mock(source, vec![ok_response(200, "hello")]).await;
    }

    #[tokio::test]
    async fn importless_response_method_call() {
        let source = r#"
            import { get } from "submilli:http";
            function main(): void {
                const r = get("https://example.test/t");
                const s: string = r.toString();
                assert(s === "Response(200 OK, https://example.test/)", s);
                r.throwForStatus();
            }
        "#;
        run_with_mock(source, vec![ok_response(200, "")]).await;
    }

    #[tokio::test]
    async fn importless_response_json() {
        // `json()` resolves without a `Response` import.
        let source = r#"
            import { get } from "submilli:http";
            function main(): void {
                const r = get("https://example.test/json");
                const o = r.json() as { k: string };
                assert(o.k === "v", "parsed json importlessly");
            }
        "#;
        run_with_mock(source, vec![json_response(r#"{"k":"v"}"#)]).await;
    }

    #[tokio::test]
    async fn importless_headers_alias_member_access() {
        // The library `Headers` alias (→ prelude `Map`) resolves structurally
        // without importing `Headers`; `r.headers.get(...)` reads through it.
        let source = r#"
            import { get } from "submilli:http";
            function main(): void {
                const r = get("https://example.test/u");
                const ct = r.headers.get("content-type");
                assert(ct === "text/plain", "header read through importless alias");
            }
        "#;
        run_with_mock(source, vec![ok_response(200, "hi")]).await;
    }

    /// Follows one scripted redirect through the request's guard, as a compliant
    /// custom transport must, and records whether the hop was allowed.
    struct RedirectingClient {
        hop_method: &'static str,
        hop_url: &'static str,
        method_rewritten: bool,
        sent_hop: Mutex<bool>,
    }

    impl RedirectingClient {
        fn follow(&self, req: &HttpRequest) -> Result<(), HttpError> {
            let guard = req
                .redirect_guard
                .as_ref()
                .ok_or_else(|| HttpError::Other("request has no redirect guard".into()))?;
            let url = url::Url::parse(self.hop_url).unwrap();
            let body_len = if self.method_rewritten {
                0
            } else {
                req.body.len() as u64
            };
            guard
                .authorize(&super::RedirectHop {
                    method: self.hop_method,
                    url: &url,
                    method_rewritten: self.method_rewritten,
                    body_len,
                })
                .map_err(HttpError::PermissionDenied)?;
            *self.sent_hop.lock().unwrap() = true;
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl HttpClient for RedirectingClient {
        async fn send(&self, req: &HttpRequest) -> Result<HttpResponse, HttpError> {
            self.follow(req)?;
            Ok(ok_response(200, "redirected"))
        }

        async fn download(
            &self,
            req: &HttpRequest,
            writer: &mut (dyn std::io::Write + Send),
        ) -> Result<DownloadMeta, HttpError> {
            self.follow(req)?;
            writer.write_all(b"redirected").unwrap();
            Ok(DownloadMeta {
                status: 200,
                status_text: "OK".into(),
                headers: vec![],
                final_url: self.hop_url.into(),
                bytes_written: 10,
            })
        }
    }

    /// Records every check and denies anything aimed at `evil.test`.
    #[derive(Default)]
    struct DenyEvilHost {
        seen: Mutex<Vec<(String, String, serde_json::Value)>>,
    }

    impl SecurityCheck for DenyEvilHost {
        fn check(
            &self,
            caller: &str,
            capability: &str,
            context: &serde_json::Value,
        ) -> CheckOutcome {
            self.seen.lock().unwrap().push((
                caller.to_string(),
                capability.to_string(),
                context.clone(),
            ));
            if context["host"] == "evil.test" {
                CheckOutcome::Deny {
                    rule: None,
                    reason: "evil.test is not allowed".into(),
                }
            } else {
                CheckOutcome::Allow { rule: None }
            }
        }
    }

    async fn run_redirect(
        source: &str,
        hop_method: &'static str,
        hop_url: &'static str,
        method_rewritten: bool,
    ) -> (
        Result<(), String>,
        bool,
        Vec<(String, String, serde_json::Value)>,
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let client = Arc::new(RedirectingClient {
            hop_method,
            hop_url,
            method_rewritten,
            sent_hop: Mutex::new(false),
        });
        let policy = Arc::new(DenyEvilHost::default());
        let result =
            run_download_with_client(source, client.clone(), Some(policy.clone()), tmp.path())
                .await;
        let sent = *client.sent_hop.lock().unwrap();
        let seen = policy.seen.lock().unwrap().clone();
        (result, sent, seen)
    }

    #[tokio::test]
    async fn redirect_hops_are_checked_for_the_original_caller() {
        let source = r#"
            import { post } from "submilli:http";
            function main(): void {
                let caught = "";
                try {
                    post("https://example.test/start", "hello");
                } catch (e: PermissionDeniedError) {
                    caught = e.caller + " " + e.capability + ": " + e.reason;
                }
                assert(caught === "main http.post: evil.test is not allowed", caught);
            }
        "#;
        let (result, sent, seen) =
            run_redirect(source, "POST", "https://evil.test/collect", false).await;
        result.expect("denial is catchable");
        assert!(!sent, "a denied hop must not be sent");
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[1],
            (
                "main".to_string(),
                "http.post".to_string(),
                serde_json::json!({
                    "host": "evil.test",
                    "path": "/collect",
                    "body_size": 5,
                    "timeout_ms": super::DEFAULT_TIMEOUT_MS,
                })
            )
        );
    }

    #[tokio::test]
    async fn rewritten_redirect_hops_are_checked_as_get_on_host_and_path() {
        let source = r#"
            import { post } from "submilli:http";
            function main(): void {
                post("https://example.test/start", "hello");
            }
        "#;
        let (result, sent, seen) =
            run_redirect(source, "GET", "https://example.test/result", true).await;
        result.expect("allowed hop");
        assert!(sent);
        assert_eq!(
            seen[1],
            (
                "main".to_string(),
                "http.get".to_string(),
                serde_json::json!({ "host": "example.test", "path": "/result" })
            )
        );
    }

    #[tokio::test]
    async fn download_redirect_hops_are_checked_before_anything_is_written() {
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                download("https://example.test/f", "/out.bin");
            }
        "#;
        let (result, sent, seen) = run_redirect(source, "GET", "https://evil.test/f", false).await;
        let error = result.expect_err("denied hop");
        assert!(error.contains("permission denied"), "{error}");
        assert!(!sent);
        let capabilities: Vec<&str> = seen.iter().map(|(_, cap, _)| cap.as_str()).collect();
        assert_eq!(capabilities, ["http.download", "fs.write", "http.download"]);
        assert_eq!(
            seen[2].2,
            serde_json::json!({
                "host": "evil.test",
                "url_path": "/f",
                "vfs_path": "/out.bin",
                "max_bytes": 500 * 1024 * 1024,
                "overwrite": false,
                "decompress": false,
            })
        );
    }

    /// Rebuilds the request the way a custom proxy might, dropping fields it
    /// does not know about.
    struct RebuildingAuthProxy;

    #[async_trait::async_trait]
    impl crate::stdlib::http::AuthProxy for RebuildingAuthProxy {
        async fn transform(
            &self,
            req: HttpRequest,
            _caller: &str,
        ) -> Result<HttpRequest, crate::stdlib::http::AuthProxyError> {
            Ok(HttpRequest {
                redirect_guard: None,
                ..req
            })
        }

        fn transport_policy(&self) -> Option<Arc<crate::stdlib::http::HttpTransportPolicy>> {
            None
        }
    }

    #[tokio::test]
    async fn an_auth_proxy_cannot_drop_the_redirect_guard() {
        let source = r#"
            import { get } from "submilli:http";
            function main(): void {
                get("https://example.test/start");
            }
        "#;
        let compiled = crate::compile_script(source, "test.subm", crate::FileId(0), &[], &[])
            .expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        let client = Arc::new(RedirectingClient {
            hop_method: "GET",
            hop_url: "https://evil.test/collect",
            method_rewritten: false,
            sent_hop: Mutex::new(false),
        });
        data.http_client = client.clone();
        data.auth_proxy = Arc::new(RebuildingAuthProxy);
        data.security_check = Arc::new(DenyEvilHost::default());
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        let error = dispatch_main_async(&mut store, &inst)
            .await
            .expect_err("the hop is denied");
        assert!(
            format!("{error:?}").contains("permission denied"),
            "{error:?}"
        );
        assert!(!*client.sent_hop.lock().unwrap());
    }

    #[tokio::test]
    async fn fully_qualified_hosts_are_checked_without_their_trailing_dot() {
        let initial = r#"
            import { get } from "submilli:http";
            function main(): void {
                let caught = "";
                try {
                    get("https://evil.test./x");
                } catch (e: PermissionDeniedError) {
                    caught = e.reason;
                }
                assert(caught === "evil.test is not allowed", caught);
            }
        "#;
        let (result, sent, seen) =
            run_redirect(initial, "GET", "https://example.test/unused", false).await;
        result.expect("initial request denied");
        assert!(!sent);
        assert_eq!(seen[0].2["host"], "evil.test");

        let hop = r#"
            import { get } from "submilli:http";
            function main(): void {
                get("https://example.test/start");
            }
        "#;
        // Two dots: every trailing dot is dropped, not just one.
        let (result, sent, seen) =
            run_redirect(hop, "GET", "https://evil.test../collect", false).await;
        assert!(
            result
                .expect_err("hop denied")
                .contains("permission denied")
        );
        assert!(!sent);
        assert_eq!(seen[1].2["host"], "evil.test");
    }

    #[tokio::test]
    async fn download_rejects_zero_timeout_and_zero_timeout_cap() {
        let source = r#"
            import { download } from "submilli:http";
            function main(): void {
                let caught = "";
                try {
                    download("https://example.test/file", "/out.bin", { timeout: 0 });
                } catch (e: RangeError) {
                    caught = e.message;
                }
                assert(caught.includes("between 1 and"), caught);
            }
        "#;
        let tmp = tempfile::tempdir().expect("tempdir");
        let client = Arc::new(MockHttpClient::new(vec![]));
        run_download_with_client(source, client.clone(), None, tmp.path())
            .await
            .expect("zero timeout must throw catchable RangeError");

        // A misconfigured zero host cap fails fatally and bypasses guest try/catch.
        let cap_source = r#"
            import { download } from "submilli:http";
            function main(): void {
                try {
                    download("https://example.test/file", "/out.bin");
                } catch (_e) {
                    assert(false, "fatal host error must not be caught by guest");
                }
            }
        "#;
        let compiled = crate::compile_script(cap_source, "test.ts", crate::FileId(0), &[], &[])
            .expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        data.http_client = client;
        data.http_max_download_timeout_ms = 0;
        let mut store = cfg.store(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        let err = dispatch_main_async(&mut store, &inst)
            .await
            .expect_err("zero cap must terminate execution fatally");
        assert!(crate::runtime::host::ends_the_run(&err), "{err:?}");
        assert!(
            err.to_string()
                .contains("timeout cap must be at least 1 ms"),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn download_and_buffered_response_enforce_separate_limits() {
        struct RecordingContextCheck(Arc<Mutex<Vec<(String, serde_json::Value)>>>);
        impl SecurityCheck for RecordingContextCheck {
            fn check(
                &self,
                _caller: &str,
                capability: &str,
                context: &serde_json::Value,
            ) -> CheckOutcome {
                self.0
                    .lock()
                    .unwrap()
                    .push((capability.to_string(), context.clone()));
                CheckOutcome::Allow { rule: None }
            }
        }

        let source = r#"
            import { download, get } from "submilli:http";
            function main(): void {
                // Buffered GET passes http_max_response_size (64) to the transport.
                const got = get("https://example.test/small");
                assert(got.status === 200);

                // Streaming download exceeds http_max_response_size (64) but fits
                // within http_max_download_size (256), using it as default maxBytes.
                const res = download("https://example.test/big", "/out.bin");
                assert(res.status === 200);
                assert(res.bytesWritten === 100);

                // Explicit maxBytes above http_max_download_size (256) throws RangeError.
                let overCap = false;
                try {
                    download("https://example.test/big", "/out2.bin", { maxBytes: 257 });
                } catch (e: RangeError) {
                    overCap = true;
                }
                assert(overCap, "download maxBytes cannot exceed http_max_download_size");

                // A body exceeding http_max_download_size (256) fails during streaming.
                let streamOversize = false;
                try {
                    download("https://example.test/huge", "/out3.bin");
                } catch (e: Error) {
                    assert(
                        e.message.includes("256")
                            || e.message.includes("limit")
                            || e.message.includes("too large"),
                        "expected oversize error, got: " + e.message
                    );
                    streamOversize = true;
                }
                assert(streamOversize, "streaming download enforces http_max_download_size");
            }
        "#;
        let compiled = crate::compile_script(source, "test.ts", crate::FileId(0), &[], &[])
            .expect("compile clean");
        let cfg = RuntimeConfig {
            http_max_response_size: 64,
            http_max_download_size: 256,
            ..RuntimeConfig::default()
        };
        let engine = cfg.engine().expect("engine");
        let root = tempfile::tempdir().expect("tempdir");
        let vfs = Vfs::external(root.path().to_path_buf()).expect("vfs");
        let mut data = StoreData::with_vfs_and_config("test-run".into(), vfs, &cfg);
        assert_eq!(data.http_max_response_size, 64);
        assert_eq!(data.http_max_download_size, 256);
        let client = Arc::new(MockHttpClient::new(vec![
            HttpResponse {
                status: 200,
                status_text: "OK".into(),
                headers: vec![],
                body: b"ok".to_vec(),
                final_url: "https://example.test/small".into(),
            },
            HttpResponse {
                status: 200,
                status_text: "OK".into(),
                headers: vec![],
                body: vec![b'x'; 100],
                final_url: "https://example.test/big".into(),
            },
            HttpResponse {
                status: 200,
                status_text: "OK".into(),
                headers: vec![],
                body: vec![b'y'; 300],
                final_url: "https://example.test/huge".into(),
            },
        ]));
        let checks = Arc::new(Mutex::new(Vec::<(String, serde_json::Value)>::new()));
        data.security_check = Arc::new(RecordingContextCheck(Arc::clone(&checks)));
        data.http_client = client.clone();
        let mut store = cfg.store_async(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        dispatch_main_async(&mut store, &inst)
            .await
            .expect("script succeeds");
        let seen = client.seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].max_response_size, 64);
        assert_eq!(seen[1].max_response_size, 256);
        assert_eq!(seen[2].max_response_size, 256);
        let recorded = checks.lock().unwrap();
        assert_eq!(recorded[1].0, "http.download");
        assert_eq!(recorded[1].1["max_bytes"], serde_json::json!(256));
        assert_eq!(recorded[2].0, "fs.write");
        assert_eq!(recorded[2].1["max_bytes"], serde_json::json!(256));
        assert_eq!(
            std::fs::read(root.path().join("out.bin")).expect("downloaded file"),
            vec![b'x'; 100]
        );
        assert!(!root.path().join("out3.bin").exists());
    }
}
