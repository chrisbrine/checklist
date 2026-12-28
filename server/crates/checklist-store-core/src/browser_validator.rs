use crate::Error;
use checklist_domain::identity::Digest;
use serde_json::Value;

/// Deterministic strong ETag computed solely from `(binding, selector, state, cursor_window)`.
/// Cursorless projections pass `cursor_window = None`; cursor-bearing projections bind both
/// the hourly bucket and a one-way `CursorKey` fingerprint.
pub fn validator_tag(
    binding: &Value,
    selector: &Value,
    state: &Value,
    cursor_window: Option<(i64, &Digest)>,
) -> Result<String, Error> {
    let hash = Digest::canonical(&(
        "checklist-browser-read-v2",
        binding,
        selector,
        cursor_window,
        state,
    ))?;
    Ok(format!("\"{hash}\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn browser_v2_tags_preserve_the_quoted_plain_and_windowed_digests() {
        let key = Digest::from_slice(&[0; 32]).unwrap();
        let tag = |window| {
            validator_tag(
                &json!({"grant": "g"}),
                &json!(["ticket", 42]),
                &json!({"rev": 3}),
                window,
            )
            .unwrap()
        };
        assert_eq!(
            tag(None),
            "\"ad0b700df5f785842dfcf3adeb011e90e9c3a1a223bc2cc9c527e36d61ef6f3d\""
        );
        assert_eq!(
            tag(Some((7, &key))),
            "\"80899b5df54f7acc4e8e1c63c43a8656f08a829056786a9d312f9e6a37bdfde3\""
        );
    }
}
