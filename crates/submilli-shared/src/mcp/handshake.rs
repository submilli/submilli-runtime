//! The check both MCP hosts, the server and the playground, make before a POST
//! reaches rmcp's `StreamableHttpService`.

use http::{HeaderMap, StatusCode};
use rmcp::model::{ClientJsonRpcMessage, ClientRequest};
use rmcp::transport::common::http_header::HEADER_SESSION_ID;

/// The refusal of a POST that names no session and is not the `initialize` that
/// opens one.
///
/// rmcp refuses such a message only after creating a session for it, which it
/// then never closes, so a host must refuse it first. A body that is not a
/// message is left to rmcp, which refuses it before creating a session.
pub fn missing_session_refusal(
    headers: &HeaderMap,
    body: &[u8],
) -> Option<(StatusCode, &'static str)> {
    let names_session = headers
        .get(HEADER_SESSION_ID)
        .is_some_and(|id| id.to_str().is_ok());
    if names_session {
        return None;
    }
    let message = serde_json::from_slice::<ClientJsonRpcMessage>(body).ok()?;
    let opens_session = matches!(
        message,
        ClientJsonRpcMessage::Request(request)
            if matches!(request.request, ClientRequest::InitializeRequest(_))
    );
    (!opens_session).then_some((
        StatusCode::UNPROCESSABLE_ENTITY,
        "Unexpected message, expect initialize request",
    ))
}
