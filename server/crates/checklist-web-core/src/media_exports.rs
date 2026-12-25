use crate::{media_rules, mp4};
use wasm_bindgen::JsError;

/// JSON metadata only. The caller retains the verified bytes and slices them in decode order.
#[wasm_bindgen::prelude::wasm_bindgen(js_name = parse_mp4_h264)]
pub fn parse_mp4_h264(bytes: &[u8]) -> Result<String, JsError> {
    let clip = mp4::parse(bytes).map_err(|error| JsError::new(&format!("{error:?}")))?;
    serde_json::to_string(&clip).map_err(|_| JsError::new("InvalidClip"))
}

/// Apply the same presentation rules to a projected review row on every surface.
#[wasm_bindgen::prelude::wasm_bindgen(js_name = mediaDisplay)]
pub fn media_display(row: &str) -> Result<String, JsError> {
    media_rules::display(row).map_err(JsError::new)
}
