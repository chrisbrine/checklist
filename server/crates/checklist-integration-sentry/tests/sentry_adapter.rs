//! Integration tests for `checklist-integration-sentry` (`CL-753`).

#[path = "sentry_adapter/actions.rs"]
mod actions;
#[path = "sentry_adapter/behavior.rs"]
mod behavior;
#[path = "sentry_adapter/conformance.rs"]
mod conformance;
#[path = "sentry_adapter/discovery.rs"]
mod discovery;
#[path = "sentry_adapter/events.rs"]
mod events;
#[path = "sentry_adapter/fixtures.rs"]
mod fixtures;
#[path = "sentry_adapter/hardening.rs"]
mod hardening;
#[path = "sentry_adapter/server.rs"]
mod server;
#[path = "sentry_adapter/server_handlers.rs"]
mod server_handlers;
