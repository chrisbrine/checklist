//! Portable browser and owner-web read protocol, selectors and JSON admission.

pub mod browser_selector;
#[cfg(not(target_arch = "wasm32"))]
pub mod gateway_metrics;
#[cfg(not(target_arch = "wasm32"))]
mod gateway_rules;
pub mod json_input;
#[cfg(not(target_arch = "wasm32"))]
pub mod metrics;
pub mod protocol;
