//! Pure wire validation for Human Request inspected-image marks.

use serde_json::{Value, json};

pub struct VerifiedTarget {
    pub digest: String,
    pub is_image: bool,
}

impl VerifiedTarget {
    pub fn from_details(digest: String, details: &Value) -> Self {
        let is_image = details["evidence_class"] == "image"
            || details["content_type"]
                .as_str()
                .is_some_and(|mime| mime.starts_with("image/"));
        Self { digest, is_image }
    }
}

pub struct ImageMarkInput<'a> {
    pub proposed: Option<&'a Value>,
    pub complete: bool,
    pub is_review_request: bool,
    pub target_attachment_id: Option<&'a str>,
    pub current_identity: &'a str,
}

pub fn validate_image_marks(
    input: ImageMarkInput<'_>,
    verified: Option<&VerifiedTarget>,
) -> Result<Value, &'static str> {
    let Some(proposed) = input.proposed.filter(|_| input.complete) else {
        return Ok(json!([]));
    };
    let items = proposed
        .as_array()
        .filter(|items| items.len() <= 1_000)
        .ok_or("INVALID_INPUT")?;
    if input.is_review_request {
        // The human-gate writer validates these against its immutable manifest.
        if !items.iter().all(exact_fields) {
            return Err("INVALID_INPUT");
        }
        return Ok(proposed.clone());
    }
    if items.is_empty() {
        return Ok(json!([]));
    }
    let artifact = input
        .target_attachment_id
        .zip(verified.filter(|target| target.is_image))
        .ok_or("REVIEW_TARGET_MISMATCH")?;
    let expected = json!({
        "artifact_id": artifact.0,
        "sha256": artifact.1.digest,
        "target_manifest_id": format!("request:{}", input.current_identity),
    });
    if items.as_slice() != std::slice::from_ref(&expected) {
        return Err("REVIEW_TARGET_MISMATCH");
    }
    Ok(json!([expected]))
}

fn exact_fields(mark: &Value) -> bool {
    mark.as_object().is_some_and(|fields| fields.len() == 3)
        && ["artifact_id", "sha256", "target_manifest_id"]
            .iter()
            .all(|name| mark[*name].is_string())
}
