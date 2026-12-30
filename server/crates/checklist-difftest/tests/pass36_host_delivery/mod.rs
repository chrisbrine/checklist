//! Pass 36 (CL-664): delivery and replies across enrolled agent host classes on a disposable
//! PostgreSQL 19 store, driven through the real MCP, hint stream and host receipt routes.
//!
//! Host classes mirror Nalgrove and the Mac: T3 container Claude and Gemini (wake eligible),
//! T3 container Codex (pickup only), an offline session and a macOS desktop session. The
//! simulated container host reads the real `GET /v1/host/deliveries/hints` stream and posts
//! the receipt the relay would post; it never runs `t3 thread send`, so these cases prove the
//! server contract, not a live T3 wake turn.

#[path = "active.rs"]
mod active;
#[path = "changed.rs"]
mod changed;
#[path = "duplicates.rs"]
mod duplicates;
#[path = "env.rs"]
mod env;
pub(crate) use checklist_difftest_support::identity as fixtures;
#[path = "flow.rs"]
mod flow;
#[path = "late_ack.rs"]
mod late_ack;
pub(crate) use checklist_difftest_support::identity::loopback as loopback;
#[path = "mac.rs"]
mod mac;
#[path = "net.rs"]
mod net;
#[path = "pickup.rs"]
mod pickup;
#[path = "plain_reply.rs"]
mod plain_reply;
#[path = "stale_route.rs"]
mod stale_route;
