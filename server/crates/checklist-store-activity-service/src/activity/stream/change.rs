use super::{Error, Value, frame};

// Both the Wasm change decoder and the gateway must accept the complete frame.
// Optional ticket hints can be dropped without losing projection invalidation.
pub(super) fn change_frame(cursor: &str, data: &Value, browser: bool) -> Result<String, Error> {
    let payload = data.to_string();
    let wire = frame("change", cursor, &payload);
    if !browser || (payload.len() <= 4096 && wire.len() <= 8192) {
        return Ok(wire);
    }
    let mut broad = data.clone();
    broad
        .as_object_mut()
        .ok_or(Error::Conflict)?
        .remove("tickets");
    let payload = broad.to_string();
    let wire = frame("change", cursor, &payload);
    if payload.len() > 4096 || wire.len() > 8192 {
        return Err(Error::CursorReset);
    }
    Ok(wire)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn browser_downgrades_oversize_deltas_without_losing_scope_or_cursor() {
        let scope = json!({"project_id":"one","projection":"tickets"});
        let mut data = scope.clone();
        data["tickets"] = json!(vec![json!({"id":"x".repeat(100)}); 50]);
        let expected = frame("change", "cursor", &scope.to_string());
        assert_eq!(change_frame("cursor", &data, true).unwrap(), expected);
        let native = change_frame("cursor", &data, false).unwrap();
        assert_eq!(native, frame("change", "cursor", &data.to_string()));
        data["project_id"] = json!("x".repeat(8192));
        let result = change_frame("cursor", &data, true);
        assert!(matches!(result, Err(Error::CursorReset)));
    }
}
