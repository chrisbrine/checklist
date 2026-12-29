//! Kernel-verified private browser-owner request scope.
//!
//! Only `checklist-server`'s private TLS browser ingress may enter this scope,
//! and only after verifying kernel socket addresses (`web_server_addr` +
//! `web_gateway_peer`), `browser_m4_enabled`, `browser.*` bearer prefix, and
//! gateway peer headers (`x-checklist-verified-user`, `x-checklist-verified-origin`,
//! `x-checklist-web-session`). Outside that bridge `current_browser_owner()` is
//! always `None`, so a browser token can never authenticate as an owner on the
//! published native API listener.

use std::future::Future;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedBrowserOwner {
    pub login: String,
    pub origin: String,
    pub session: String,
}

tokio::task_local! {
    static BROWSER_OWNER: VerifiedBrowserOwner;
}

/// Run an authenticated private-ingress handler with a verified browser owner peer.
pub async fn with_verified_browser_owner<F: Future>(
    peer: VerifiedBrowserOwner,
    future: F,
) -> F::Output {
    BROWSER_OWNER.scope(peer, future).await
}

/// Return the verified browser owner peer if and only if running inside the
/// private TLS browser ingress.
pub fn current_browser_owner() -> Option<VerifiedBrowserOwner> {
    BROWSER_OWNER.try_with(Clone::clone).ok()
}

/// True only when `access` is a `browser.*` token inside a verified browser-owner
/// private-ingress request.
pub fn is_browser_owner_token(access: &str) -> bool {
    access.starts_with("browser.") && current_browser_owner().is_some()
}

/// True for a native `owner.access.` token or a verified browser-owner `browser.` token.
pub fn is_owner_token(access: &str) -> bool {
    access.starts_with("owner.access.") || is_browser_owner_token(access)
}
