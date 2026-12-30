//! A removal that commits while a preview reads the bytes of its selected file.

use super::{selected_cases::assert_preview_operation, *};

pub(super) async fn assert_selected_removal(
    h: &Harness,
    transfers: &Transfers<'_>,
    round: &Value,
    text: &str,
    project: &str,
) {
    let owner = User::Owner;
    let id = transfers
        .upload(project, "Selected.txt", text.as_bytes())
        .await;
    let args = json!({"round_id":round["id"],"sources":[{"object_id":id}]});
    let proof = h.sign(owner, Method::Preview, &args).await;
    let first = h.send(owner, Method::Preview, &args, &proof).await.unwrap();
    let operation = Uuid::parse_str(first["operation_id"].as_str().unwrap()).unwrap();
    assert_preview_operation(h, operation, &args, text).await;
    assert_interrupted_then_replayed(h, owner, project, (&args, &proof, &first), text).await;
}

async fn assert_interrupted_then_replayed(
    h: &Harness,
    owner: User,
    project: &str,
    (args, proof, first): (&Value, &crate::harness::Signed, &Value),
    text: &str,
) {
    let pending = h.start(owner, Method::Preview, first).await;
    advance_removal(h, project).await;
    let before = intake_records(h).await;
    let error = h.finish(Method::Preview, pending).await.unwrap_err();
    assert!(matches!(error, Error::Interrupted));
    assert_eq!(intake_records(h).await, before);
    // It wrote nothing, so it is queued again and reads the file once more.
    let again = h.start(owner, Method::Preview, first).await;
    h.finish(Method::Preview, again).await.unwrap();
    let replay = h.send(owner, Method::Preview, args, proof).await.unwrap();
    let row = &replay["data"]["rows"][0];
    assert_eq!(row["sha256"], sha256(text.as_bytes()));
}

async fn intake_records(h: &Harness) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records WHERE family IN ('media_intake','media_intake_plan','media_intake_row')",
    ).fetch_one(&h.fixture.pool).await.unwrap()
}
