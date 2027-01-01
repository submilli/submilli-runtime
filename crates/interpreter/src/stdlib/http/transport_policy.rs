//! Request-scoped blueprint restrictions, independent of the blueprint parser.

use url::Url;

use crate::stdlib::url::host_without_trailing_dots;

/// Custom HTTP transports must check the initial destination and every redirect
/// with this policy before sending. A request without a policy keeps the
/// embedder's existing transport behavior.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpTransportPolicy {
    pub allow_insecure_http: bool,
    /// Ordered, first-match-wins host rules, including their cleartext opt-ins.
    pub auth_proxy_hosts: Vec<(String, bool)>,
    /// Set for a request that carries credentials, after auth-proxy injection or
    /// to an OAuth token endpoint. Never forward them to a different scheme,
    /// host, or effective port.
    pub same_origin_redirects: bool,
}

impl HttpTransportPolicy {
    pub fn check_destination(&self, url: &Url) -> Result<(), TransportPolicyError> {
        match url.scheme() {
            "https" => return Ok(()),
            "http" => {}
            _ => return Err(TransportPolicyError::UnsupportedScheme),
        }
        if !self.allow_insecure_http {
            return Err(TransportPolicyError::BlueprintRequiresHttps);
        }
        let target_host = host_without_trailing_dots(url);
        if let Some((host, false)) = self
            .auth_proxy_hosts
            .iter()
            .find(|(host, _)| target_host.eq_ignore_ascii_case(host.trim_end_matches('.')))
        {
            return Err(TransportPolicyError::RuleRequiresHttps(host.clone()));
        }
        Ok(())
    }

    /// Check a WebSocket destination against this transport policy.
    /// Requires `wss://` unless `allow_insecure_http` is enabled, and unconditionally
    /// refuses `ws://` for hosts covered by `auth_proxy_hosts` because `submilli:ws`
    /// never injects auth-proxy credentials.
    pub fn check_ws_destination(&self, url: &Url) -> Result<(), TransportPolicyError> {
        match url.scheme() {
            "wss" => return Ok(()),
            "ws" => {}
            _ => return Err(TransportPolicyError::UnsupportedWsScheme),
        }
        if !self.allow_insecure_http {
            return Err(TransportPolicyError::BlueprintRequiresWss);
        }
        let target_host = host_without_trailing_dots(url);
        if let Some((host, _)) = self
            .auth_proxy_hosts
            .iter()
            .find(|(host, _)| target_host.eq_ignore_ascii_case(host.trim_end_matches('.')))
        {
            return Err(TransportPolicyError::AuthProxyHostRequiresWss(host.clone()));
        }
        Ok(())
    }

    pub fn check_redirect(&self, initial: &Url, next: &Url) -> Result<(), TransportPolicyError> {
        self.check_destination(next)?;
        if self.same_origin_redirects && initial.origin() != next.origin() {
            return Err(TransportPolicyError::CrossOriginRedirect);
        }
        Ok(())
    }
}

/// Contains no request URL, headers, or query values, so credentials cannot
/// leak through a policy diagnostic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportPolicyError {
    BlueprintRequiresHttps,
    RuleRequiresHttps(String),
    BlueprintRequiresWss,
    AuthProxyHostRequiresWss(String),
    CrossOriginRedirect,
    UnsupportedScheme,
    UnsupportedWsScheme,
}

impl std::fmt::Display for TransportPolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BlueprintRequiresHttps => f.write_str(
                "HTTPS required: blueprint allow_insecure_http is false; use HTTPS or explicitly enable allow_insecure_http in the blueprint",
            ),
            Self::RuleRequiresHttps(host) => write!(
                f,
                "HTTPS required: auth_proxy rule for host '{host}' requires its own allow_insecure_http: true",
            ),
            Self::BlueprintRequiresWss => f.write_str(
                "WSS required: cleartext ws:// is disabled unless allow_insecure_http is enabled",
            ),
            Self::AuthProxyHostRequiresWss(host) => write!(
                f,
                "WSS required: host '{host}' has an auth_proxy rule and cannot be contacted over cleartext ws://",
            ),
            Self::CrossOriginRedirect => f.write_str(
                "a request with credentials requires a same-origin redirect (same scheme, host, and effective port)",
            ),
            Self::UnsupportedScheme => f.write_str("HTTP requests require an http or https URL"),
            Self::UnsupportedWsScheme => {
                f.write_str("WebSocket requests require a ws or wss URL")
            }
        }
    }
}

impl std::error::Error for TransportPolicyError {}
