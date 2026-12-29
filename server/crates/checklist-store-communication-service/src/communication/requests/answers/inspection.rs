use super::*;
pub(super) use checklist_domain::communication::request_inspection::VerifiedTarget;
use checklist_domain::communication::request_inspection::{ImageMarkInput, validate_image_marks};

pub(super) fn marks(
    context: &AnswerContext<'_, '_>,
    verified: Option<&VerifiedTarget>,
) -> Result<Value, Fault> {
    let input = ImageMarkInput {
        proposed: context.args.get("inspected_images"),
        complete: context.input.complete,
        is_review_request: context.request.details["review_request_id"].is_string(),
        target_attachment_id: context.request.form["target_attachment_id"].as_str(),
        current_identity: &context.input.current_identity,
    };
    validate_image_marks(input, verified).map_err(Fault::code)
}
