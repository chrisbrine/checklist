//! Pass 36 (CL-664): delivery and replies across enrolled agent host classes on a disposable
//! PostgreSQL 19 store, driven through the real MCP, hint stream and host receipt routes.
//!
//! Host classes mirror Nalgrove and the Mac: T3 container Claude and Gemini (wake eligible),
//! T3 container Codex (pickup only), an offline session and a macOS desktop session. The
//! simulated container host reads the real `GET /v1/host/deliveries/hints` stream and posts
//! the receipt the relay would post; it never runs `t3 thread send`, so these cases prove the
//! server contract, not a live T3 wake turn.

#[path = "pass36_host_delivery/active.rs"]
mod active;
#[path = "pass36_host_delivery/changed.rs"]
mod changed;
#[path = "pass36_host_delivery/duplicates.rs"]
mod duplicates;
#[path = "pass36_host_delivery/env.rs"]
mod env;
#[path = "identity/fixtures.rs"]
pub mod fixtures;
#[path = "pass36_host_delivery/flow.rs"]
mod flow;
#[path = "pass36_host_delivery/late_ack.rs"]
mod late_ack;
#[path = "identity/loopback.rs"]
pub mod loopback;
#[path = "pass36_host_delivery/mac.rs"]
mod mac;
#[path = "pass36_host_delivery/net.rs"]
mod net;
#[path = "pass36_host_delivery/pickup.rs"]
mod pickup;
#[path = "pass36_host_delivery/plain_reply.rs"]
mod plain_reply;
#[path = "pass36_host_delivery/stale_route.rs"]
mod stale_route;
