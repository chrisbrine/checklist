//! Scoped project and ticket projection decoding for the browser.

#[cfg(any(target_arch = "wasm32", test))]
mod reads;

#[cfg(any(target_arch = "wasm32", test))]
mod owner;

#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsError;

/// Decode the authenticated GET /v1/projects response for the browser list.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(js_name = decodeProjects)]
pub fn decode_projects(response: &str) -> Result<String, JsError> {
    reads::projects(response).map_err(JsError::new)
}

/// Decode projects and the covered SSE frontier from the same bootstrap snapshot.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(js_name = decodeBootstrap)]
pub fn decode_bootstrap(response: &str) -> Result<String, JsError> {
    reads::bootstrap(response).map_err(JsError::new)
}

/// Replace the stored allowed project IDs used when a scope sets `use_stored_projects: true`.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(js_name = setAllowedProjects)]
pub fn set_allowed_projects(ids_json: &str) -> Result<(), JsError> {
    protocol::set_stored_projects(ids_json).map_err(JsError::new)
}

/// Clear the stored allowed project IDs on session wipe.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(js_name = clearAllowedProjects)]
pub fn clear_allowed_projects() {
    protocol::clear_stored_projects();
}

// Every build has these decoders, so that the server suites read an answer as the page does (CL-993).
mod rich;

// One function for each read of the page.
pub use rich::*;

// The limits that they check.
pub use checklist_domain::protocol;

/// Decode an owner write receipt for the selected project, method and command ID.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(js_name = decodeCommandReceipt)]
pub fn decode_command_receipt(body: &str, scope: &str) -> Result<String, JsError> {
    owner::decode(body, scope).map_err(JsError::new)
}

pub mod media_rules;
pub mod mp4;

mod workspace;
pub use workspace::*;

#[cfg(target_arch = "wasm32")]
mod media_exports;

#[cfg(target_arch = "wasm32")]
pub use media_exports::*;
