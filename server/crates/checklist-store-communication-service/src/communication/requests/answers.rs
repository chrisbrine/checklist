mod validation;
use validation::AnswerInput;
mod files;
mod inspection;
use super::forms::{answer_text, entry_array, validated_answers};
use super::*;
use files::validated_files;

mod phases;
struct AnswerContext<'a, 'proof> {
    request: &'a Request,
    args: &'a Value,
    owner: &'a VerifiedOwner,
    hooks: Option<&'a ApprovalContext<'proof>>,
    task: &'a str,
    input: &'a AnswerInput<'a>,
}
pub(in crate::communication) async fn answer(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    request: &Request,
    args: &Value,
    owner: Option<&VerifiedOwner>,
    hooks: Option<&ApprovalContext<'_>>,
) -> Result<Value, Fault> {
    let owner = owner.ok_or_else(|| Fault::code("HUMAN_CHANNEL_REQUIRED"))?;
    let proof = owner.proof_id();
    let input = validation::input(request, args)?;
    let task = request
        .task
        .as_deref()
        .ok_or_else(|| Fault::code("NOT_FOUND"))?;
    let ticket = messages::ticket(db, work.project, task).await?;
    let files = validated_files(db, work, task, request, args, input.requires_complete).await?;
    if input.partial
        && input.answers.is_empty()
        && files.is_empty()
        && input.explanation.trim().is_empty()
    {
        return Err(Fault::code("ANSWER_INCOMPLETE"));
    }
    let context = AnswerContext {
        request,
        args,
        owner,
        hooks,
        task,
        input: &input,
    };
    let verified_digest = phases::verified_target(db, work, &context).await?;
    if input.complete {
        checklist_store_owner::request_detail::validate_review_answer(
            db,
            work.project,
            &request.id,
            args,
        )
        .await
        .map_err(review_fault)?;
    }
    let response = phases::save_response(
        db,
        work,
        &context,
        proof,
        &files,
        verified_digest.as_deref(),
    )
    .await?;
    let note = phases::continuation_note(db, work, &context, &ticket, &response).await?;
    let gate = phases::gate(db, work, &context, &response).await?;
    phases::finish(db, work, &context, &response, note, gate).await
}
