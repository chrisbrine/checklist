//! Bounded redirect policy: max 3 hops, HTTPS-only, cross-host credential stripping (§8.2).
pub use crate::protocol::MAX_REDIRECT_HOPS;
pub(super) use crate::protocol::{
    HostPort, RedirectHopState, apply_redirect_hop, is_redirect_status, resolve_redirect_url,
};
