//! The host's MCP endpoint, `/mcp/{blueprint}`: the eight tools an agent on the
//! production server sees, served over rmcp's streamable-HTTP transport.
//!
//! Copied from `submilli-server`'s `mcp/router.rs` (the handler, the
//! `initialize` pre-check, DELETE answered 204 once the session is closed) and
//! `mcp/server.rs` (`call_tool`, which reports each tool call as an event). The
//! host builds a separate service for each registered project blueprint. Every request
//! needs one of the playground's tokens, and rmcp's default `Host` check stays
//! on, so only a loopback name reaches the endpoint.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use rmcp::transport::common::http_header::HEADER_SESSION_ID;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use submilli_blueprint::Blueprint;
use submilli_build::PackageStore;
use submilli_shared::mcp::handshake::missing_session_refusal;
use tower::ServiceExt;

use super::auth::{ApiToken, authenticate};
use super::blueprints::{AppliedBlueprint, Blueprints};
use super::record::events::EventHub;
use super::run::RunHost;
use super::sessions::Sessions;
use super::volumes::Volumes;

mod packages;
mod session;
mod tools;

#[cfg(test)]
mod tests;

use session::{EXPLICIT_DELETE, HostSessionManager, HostSessionStore, initialize_binding_error};
use tools::SubmilliMcp;

/// What the endpoint's sessions and tools share.
#[derive(Clone)]
pub(crate) struct Shared {
    pub(crate) run: Arc<RunHost>,
    pub(crate) sessions: Arc<Sessions>,
    pub(crate) blueprints: Arc<Blueprints>,
    pub(crate) volumes: Arc<Volumes>,
    pub(crate) package_store: PackageStore,
    /// Where each tool call is reported; `None` reports none.
    pub(crate) events: Option<Arc<EventHub>>,
}

impl Shared {
    /// The blueprint in force, when it is the one `name` addresses.
    async fn blueprint(&self, name: &str) -> Option<AppliedBlueprint> {
        self.blueprints.named(name).await
    }
}

/// The endpoint, ready to mount with [`routes`].
pub(crate) struct McpHost {
    endpoints: BTreeMap<String, McpEndpoint>,
    shared: Arc<Shared>,
    tokens: Arc<[ApiToken]>,
}

struct McpEndpoint {
    transport: StreamableHttpService<SubmilliMcp, HostSessionManager>,
    sessions: Arc<HostSessionManager>,
    /// Serializes DELETEs, so a retry sees the first one's close.
    deletion: tokio::sync::Mutex<()>,
}

/// Who called, by the name of the token they presented.
#[derive(Clone)]
struct Caller(String);

impl McpHost {
    /// The endpoint for the blueprint the host serves, `blueprint_name`, open to
    /// callers holding one of `tokens`.
    #[cfg(test)]
    pub(crate) fn new(shared: Shared, tokens: Arc<[ApiToken]>, blueprint_name: &str) -> Self {
        Self::new_many(shared, tokens, &[blueprint_name.to_owned()])
    }

    /// One isolated transport/session manager for each registered project name.
    pub(crate) fn new_many(shared: Shared, tokens: Arc<[ApiToken]>, names: &[String]) -> Self {
        let shared = Arc::new(shared);
        let endpoints = names
            .iter()
            .map(|name| (name.clone(), McpEndpoint::new(Arc::clone(&shared), name)))
            .collect();
        Self {
            endpoints,
            shared,
            tokens,
        }
    }
}

impl McpEndpoint {
    fn new(shared: Arc<Shared>, blueprint_name: &str) -> Self {
        // Default loopback Host checks and stateful session recovery remain on.
        let mut config = StreamableHttpServerConfig::default()
            .with_stateful_mode(true)
            .with_sse_keep_alive(None)
            .with_sse_retry(None);
        config.session_store = Some(Arc::new(HostSessionStore::new(
            Arc::clone(&shared),
            blueprint_name.to_owned(),
        )));
        let sessions = Arc::new(HostSessionManager::new(
            Arc::clone(&shared),
            blueprint_name.to_owned(),
        ));
        let factory = {
            let shared = Arc::clone(&shared);
            let name = blueprint_name.to_owned();
            move || Ok(SubmilliMcp::new(Arc::clone(&shared), name.clone()))
        };
        Self {
            transport: StreamableHttpService::new(factory, Arc::clone(&sessions), config),
            sessions,
            deletion: tokio::sync::Mutex::new(()),
        }
    }
}

/// `/mcp/{blueprint}`, every method.
pub(crate) fn routes(host: Arc<McpHost>) -> Router {
    Router::new()
        .route("/mcp/{blueprint}", any(handle))
        .with_state(host)
}

async fn handle(
    State(host): State<Arc<McpHost>>,
    Path(blueprint): Path<String>,
    mut req: Request,
) -> Response {
    let Some(token) = authenticate(&host.tokens, req.headers()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    req.extensions_mut().insert(Caller(token.name().to_owned()));
    let Some(endpoint) = host.endpoints.get(&blueprint) else {
        return (
            StatusCode::NOT_FOUND,
            format!("unknown blueprint: {blueprint}"),
        )
            .into_response();
    };
    let Some(applied) = host.shared.blueprint(&blueprint).await else {
        return (
            StatusCode::NOT_FOUND,
            format!("unknown blueprint: {blueprint}"),
        )
            .into_response();
    };

    // Checked here, not in rmcp's session layer, which answers any
    // `initialize_session` error with a bare 500.
    let req = match check_initialize(&applied.blueprint, req).await {
        Ok(req) => req,
        Err(response) => return *response,
    };

    let terminates_session = req.method() == Method::DELETE;
    let _deletion = if terminates_session {
        match hold_deletion(endpoint, req.headers()).await {
            Ok(guard) => Some(guard),
            Err(response) => return *response,
        }
    } else {
        None
    };

    let mut response = match EXPLICIT_DELETE
        .scope(terminates_session, endpoint.transport.clone().oneshot(req))
        .await
    {
        Ok(resp) => resp.map(Body::new),
        Err(infallible) => match infallible {},
    };
    // rmcp answers a termination with 202, but the session is already closed by
    // then, and MCP clients that accept only 200 or 204 report the 202 as a
    // failed termination.
    if terminates_session && response.status() == StatusCode::ACCEPTED {
        *response.status_mut() = StatusCode::NO_CONTENT;
    }
    response
}

/// Hold the DELETE lock, so a retry sees the first one's close; a DELETE for a
/// session that is not open is answered 404 here.
async fn hold_deletion<'a>(
    host: &'a McpEndpoint,
    headers: &axum::http::HeaderMap,
) -> Result<tokio::sync::MutexGuard<'a, ()>, Box<Response>> {
    let guard = host.deletion.lock().await;
    if let Some(id) = headers.get(HEADER_SESSION_ID).and_then(|v| v.to_str().ok()) {
        match host.sessions.contains_session(id).await {
            Ok(true) => {}
            Ok(false) => return Err(Box::new(StatusCode::NOT_FOUND.into_response())),
            Err(error) => return Err(Box::new(storage_unavailable(&error))),
        }
    }
    Ok(guard)
}

/// The 500 for a session the storage could not be asked about.
fn storage_unavailable(error: &anyhow::Error) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("session storage unavailable: {error:#}"),
    )
        .into_response()
}

/// Refuse, with a 400, an `initialize` whose variables or secrets do not satisfy
/// `blueprint`, and, with a 422, any other message sent without a session.
/// Anything else passes through for rmcp.
async fn check_initialize(blueprint: &Blueprint, req: Request) -> Result<Request, Box<Response>> {
    if req.method() != Method::POST {
        return Ok(req);
    }
    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return Err(Box::new(
            (StatusCode::BAD_REQUEST, "unreadable request body").into_response(),
        ));
    };
    if let Some(err) = initialize_binding_error(blueprint, &parts, &bytes) {
        return Err(Box::new((StatusCode::BAD_REQUEST, err).into_response()));
    }
    if let Some(refusal) = missing_session_refusal(&parts.headers, &bytes) {
        return Err(Box::new(refusal.into_response()));
    }
    Ok(Request::from_parts(parts, Body::from(bytes)))
}
