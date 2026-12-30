use super::*;

const FOLDER_REQUEST: &str = "workspace-folder-question";
const FOLDER_QUESTION: &str = "proposed-folder";
const EITHER_REQUEST: &str = "workspace-either-question";
const EITHER_QUESTION: &str = "proposed-either";
const STALE_REQUEST: &str = "workspace-stale-form-question";
const STALE_QUESTION: &str = "proposed-stale";

fn ref_args(
    workspace: i64,
    kind: &str,
    name: &str,
    request_binding: (&str, &str, i64),
    prior: Option<&Value>,
) -> Value {
    let local_ref = Uuid::new_v4();
    let digest = Digest::hash(local_ref.as_bytes());
    let mut args = json!({
        "task_id": TASK,
        "expected_ticket_revision": 1,
        "workspace_revision": workspace,
        "file": {"local_ref": local_ref, "kind": kind, "name": name, "size": 4096, "sha256": digest},
        "request": {
            "request_id": request_binding.0,
            "expected_revision": 1,
            "form_revision": request_binding.2,
            "file_request_id": request_binding.1,
        }
    });
    if let Some(prior) = prior {
        args["attachment_id"] = prior["id"].clone();
        args["expected_revision"] = prior["revision"].clone();
    }
    args
}

fn answer_ref(request_id: &str, question_id: &str, form_rev: i64, reference: &Value) -> Value {
    json!({
        "request_id": request_id,
        "expected_revision": 1,
        "form_revision": form_rev,
        "files": [{
            "file_request_id": question_id,
            "reference_refs": [{
                "attachment_id": reference["id"],
                "revision": reference["revision"],
                "sha256": reference["sha256"],
            }],
        }]
    })
}

async fn assert_answer_conflict(h: &Harness, body: Value, code: &str) {
    let signed = h.signed("human_request_answer", PROJECT, body, None).await;
    assert_eq!(
        h.send(&signed, StatusCode::CONFLICT).await["error"]["code"],
        code
    );
}

async fn assert_folder_answer_recorded(h: &Harness, dir_v2: &Value) {
    let bad_copy = json!({
        "request_id": FOLDER_REQUEST, "expected_revision": 1, "form_revision": 1,
        "files": [{
            "file_request_id": FOLDER_QUESTION,
            "object_refs": [{"object_id": Uuid::new_v4(), "object_version": 1, "sha256": Digest::hash(b"x")}],
        }]
    });
    assert_answer_conflict(h, bad_copy, "FILE_ACCESS_REQUIRED").await;
    let dir_ans = answer_ref(FOLDER_REQUEST, FOLDER_QUESTION, 1, dir_v2);
    assert!(
        !h.command("human_request_answer", PROJECT, dir_ans.clone(), None)
            .await
            .is_null()
    );
    let recorded: Value = sqlx::query_scalar(
        "SELECT payload->'files' FROM checklist.request_responses WHERE project_id=$1 AND request_id=$2",
    )
    .bind(PROJECT)
    .bind(FOLDER_REQUEST)
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(recorded, dir_ans["files"]);
}

#[checklist_test_pg::pg_test]
async fn owner_folder_save_relink_expiry_and_answer_hold_end_to_end() {
    let h = Harness::new().await;
    let machine = h.machine().await;
    h.bind(&machine, 1).await;

    let binding = (FOLDER_REQUEST, FOLDER_QUESTION, 1);
    let dir_args = ref_args(2, "directory", "sprites", binding, None);
    for bad_ttl in [0, 61] {
        let expired = h
            .signed_with_ttl(SAVE, PROJECT, dir_args.clone(), Some(&machine), bad_ttl)
            .await;
        assert_eq!(
            h.send(&expired, StatusCode::CONFLICT).await["error"]["code"],
            "MACHINE_PROOF_REFUSED"
        );
    }
    let dir_v1 = h.command(SAVE, PROJECT, dir_args, Some(&machine)).await;
    assert_eq!(dir_v1["kind"], "directory");
    assert_eq!(dir_v1["revision"], 1);
    let relink = ref_args(2, "directory", "sprites-v2", binding, Some(&dir_v1));
    let dir_v2 = h
        .command(SAVE, PROJECT, relink.clone(), Some(&machine))
        .await;
    assert_eq!(dir_v2["id"], dir_v1["id"]);
    assert_eq!(dir_v2["revision"], 2);
    h.refused(
        SAVE,
        PROJECT,
        relink,
        &machine,
        (StatusCode::PRECONDITION_FAILED, "REVISION_CONFLICT"),
    )
    .await;
    assert_folder_answer_recorded(&h, &dir_v2).await;
}

#[checklist_test_pg::pg_test]
async fn owner_either_and_stale_form_revision_contracts_hold_end_to_end() {
    let h = Harness::new().await;
    let machine = h.machine().await;
    h.bind(&machine, 1).await;

    // Server accepts kind="file" for "either" questions and refuses kind="directory" (matching aligned client).
    let either = (EITHER_REQUEST, EITHER_QUESTION, 1);
    let either_dir = ref_args(2, "directory", "assets", either, None);
    h.refused(
        SAVE,
        PROJECT,
        either_dir,
        &machine,
        (StatusCode::CONFLICT, "REQUEST_CHANGED"),
    )
    .await;
    let either_file = ref_args(2, "file", "spec.txt", either, None);
    let saved_either = h.command(SAVE, PROJECT, either_file, Some(&machine)).await;
    let either_ans = answer_ref(EITHER_REQUEST, EITHER_QUESTION, 1, &saved_either);
    assert!(
        !h.command("human_request_answer", PROJECT, either_ans, None)
            .await
            .is_null()
    );

    // Stale form_revision local reference cannot be reused after form_revision increments (matches f-1 fix).
    let stale_args = ref_args(
        2,
        "file",
        "old.key",
        (STALE_REQUEST, STALE_QUESTION, 1),
        None,
    );
    let saved_v1 = h.command(SAVE, PROJECT, stale_args, Some(&machine)).await;
    sqlx::query(
        "UPDATE checklist.human_requests SET form_revision=2 WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(STALE_REQUEST)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    let stale_body = answer_ref(STALE_REQUEST, STALE_QUESTION, 2, &saved_v1);
    assert_answer_conflict(&h, stale_body, "FILE_ACCESS_REQUIRED").await;
}
