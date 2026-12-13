use super::*;

pub(super) fn marks(
    context: &AnswerContext<'_, '_>,
    verified_digest: Option<&str>,
) -> Result<Value, Fault> {
    let Some(proposed) = context
        .args
        .get("inspected_images")
        .filter(|_| context.input.complete)
    else {
        return Ok(json!([]));
    };
    let items = proposed
        .as_array()
        .filter(|items| items.len() <= 1_000)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if context.request.details["review_request_id"].is_string() {
        // The human-gate writer validates these against its immutable manifest.
        if !items.iter().all(exact_fields) {
            return Err(Fault::code("INVALID_INPUT"));
        }
        return Ok(proposed.clone());
    }
    if items.is_empty() {
        return Ok(json!([]));
    }
    let artifact = context.request.form["target_attachment_id"]
        .as_str()
        .zip(verified_digest)
        .ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?;
    let expected = json!({"artifact_id":artifact.0,"sha256":artifact.1,
        "target_manifest_id":format!("request:{}", context.input.current_identity)});
    if items.as_slice() != std::slice::from_ref(&expected) {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    Ok(json!([expected]))
}

fn exact_fields(mark: &Value) -> bool {
    mark.as_object().is_some_and(|fields| fields.len() == 3)
        && ["artifact_id", "sha256", "target_manifest_id"]
            .iter()
            .all(|name| mark[*name].is_string())
}
