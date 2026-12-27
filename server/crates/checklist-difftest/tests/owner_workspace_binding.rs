//! Owner-local workspace routes through assembled command admission and queries.

#[path = "owner_workspace_binding/contracts.rs"]
mod contracts;
#[path = "owner_workspace_binding/harness.rs"]
mod harness;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

use checklist_api_registry::registry::{Access, deployment_routes};
use checklist_domain::identity::Digest;
use checklist_store_identity::Credentials;
use harness::{Harness, Machine};
use identity_fixture::{OTHER_PROJECT, PROJECT};
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

const BIND: &str = "project_workspace_bind";
const SAVE: &str = "attachment_reference_save";
const REVEAL: &str = "source_execution_reveal";
const TASK: &str = "workspace-ticket";
const REQUEST: &str = "workspace-file-question";
const QUESTION: &str = "proposed-evidence";

#[test]
fn owner_workspace_file_commands_are_in_the_client_manifest() {
    let routes = deployment_routes().unwrap();
    for method in [BIND, SAVE, REVEAL] {
        assert!(routes.iter().any(|route| {
            route.method == "POST"
                && route.path == format!("/v1/commands/{method}")
                && route.access == Access::Client
        }));
    }
}

#[tokio::test]
async fn owner_workspace_bind_replay_and_live_scope() {
    let h = Harness::new().await;
    let (machine, reader) = h.machine_with_reader().await;
    h.refused(
        BIND,
        PROJECT,
        machine.bind_args(1),
        &machine.with_wrong_key(),
        (StatusCode::CONFLICT, "MACHINE_PROOF_REFUSED"),
    )
    .await;
    let root = h.bind(&machine, 1).await;
    assert_eq!(root["workspace_revision"], 2);
    assert_eq!(root["workspace_label"], "Synthetic workspace");
    assert_owner_workspace_projection(&h, &reader).await;

    let signed = h
        .signed(BIND, PROJECT, machine.bind_args(2), Some(&machine))
        .await;
    let first = h.send(&signed, StatusCode::OK).await;
    let retry = h.send(&signed, StatusCode::OK).await;
    assert_eq!(first["data"], retry["data"]);
    assert_eq!(first["data"]["workspace_revision"], 3);
    h.refused(
        BIND,
        PROJECT,
        machine.bind_args(2),
        &machine,
        (StatusCode::PRECONDITION_FAILED, "REVISION_CONFLICT"),
    )
    .await;
    h.refused(
        BIND,
        OTHER_PROJECT,
        machine.bind_args(1),
        &machine,
        (StatusCode::CONFLICT, "MACHINE_PROOF_REFUSED"),
    )
    .await;
    let pending = h
        .signed(BIND, PROJECT, machine.bind_args(3), Some(&machine))
        .await;
    h.revoke_machine_grant(&machine).await;
    assert!(h.settings(PROJECT).await.get("workspace_binding").is_none());
    h.revoke_owner_grant().await;
    assert!(
        h.send(&pending, StatusCode::FORBIDDEN)
            .await
            .get("data")
            .is_none()
    );
}

async fn assert_owner_workspace_projection(h: &Harness, reader: &Credentials) {
    let settings = h.settings(PROJECT).await;
    assert_eq!(settings["workspace_binding"]["revision"], 2);
    assert_eq!(settings["settings_revision"], 2);
    assert!(
        h.settings_as(PROJECT, reader)
            .await
            .get("workspace_binding")
            .is_none()
    );
    let listing = h.read("project_list", &[]).await;
    let row = listing["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == PROJECT)
        .unwrap();
    assert_eq!(row["workspace_label"], "Synthetic workspace");
}

#[tokio::test]
async fn owner_reference_capture_relink_and_request_answer_are_exact() {
    let h = Harness::new().await;
    let machine = h.machine().await;
    h.bind(&machine, 1).await;
    let captured = h
        .command(SAVE, PROJECT, file_args(2, None, None), Some(&machine))
        .await;
    let rows = h
        .read(
            "attachment_list",
            &[("project_id", PROJECT), ("task_id", TASK)],
        )
        .await;
    assert_eq!(
        rows["attachments"][0]["local_reference"]["local_ref"],
        captured["local_ref"]
    );
    h.refused(
        SAVE,
        PROJECT,
        file_args(2, None, Some("foreign-ticket")),
        &machine,
        (StatusCode::NOT_FOUND, "NOT_FOUND"),
    )
    .await;

    let relinked = h
        .command(
            SAVE,
            PROJECT,
            file_args(2, Some(&captured), None),
            Some(&machine),
        )
        .await;
    assert_eq!(relinked["id"], captured["id"]);
    assert_eq!(relinked["revision"], 2);
    h.refused(
        SAVE,
        PROJECT,
        file_args(2, Some(&captured), None),
        &machine,
        (StatusCode::PRECONDITION_FAILED, "REVISION_CONFLICT"),
    )
    .await;
    assert_request_uses_current_reference(&h, &machine, &relinked).await;

    h.bind(&machine, 2).await;
    h.refused(
        SAVE,
        PROJECT,
        file_args(2, Some(&relinked), None),
        &machine,
        (StatusCode::PRECONDITION_FAILED, "REVISION_CONFLICT"),
    )
    .await;
    let rows = h
        .read(
            "attachment_list",
            &[("project_id", PROJECT), ("task_id", TASK)],
        )
        .await;
    assert!(rows["attachments"][0].get("local_reference").is_none());
}

async fn assert_request_uses_current_reference(h: &Harness, machine: &Machine, unrelated: &Value) {
    let mut args = file_args(2, None, None);
    args["request"] = json!({"request_id":REQUEST,"expected_revision":1,"form_revision":1,
        "file_request_id":QUESTION});
    let mut stale = args.clone();
    stale["request"]["form_revision"] = json!(2);
    h.refused(
        SAVE,
        PROJECT,
        stale,
        machine,
        (StatusCode::CONFLICT, "REQUEST_CHANGED"),
    )
    .await;
    let captured = h.command(SAVE, PROJECT, args, Some(machine)).await;
    let signed = h
        .signed("human_request_answer", PROJECT, response(unrelated), None)
        .await;
    let failed = h.send(&signed, StatusCode::CONFLICT).await;
    assert_eq!(failed["error"]["code"], "FILE_ACCESS_REQUIRED");
    let answer = h
        .command("human_request_answer", PROJECT, response(&captured), None)
        .await;
    assert!(!answer.is_null());
    let recorded: Value = sqlx::query_scalar(
        "SELECT payload->'files' FROM checklist.request_responses WHERE project_id=$1 AND request_id=$2",
    ).bind(PROJECT).bind(REQUEST).fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(recorded, response(&captured)["files"]);
}

fn response(reference: &Value) -> Value {
    json!({"request_id":REQUEST,"expected_revision":1,"form_revision":1,"files":[{
        "file_request_id":QUESTION,"reference_refs":[{
            "attachment_id":reference["id"],"revision":reference["revision"],"sha256":reference["sha256"],
        }],
    }]})
}

fn file_args(workspace: i64, prior: Option<&Value>, task: Option<&str>) -> Value {
    let local_ref = Uuid::new_v4();
    let digest = Digest::hash(local_ref.as_bytes());
    let mut args = json!({"task_id":task.unwrap_or(TASK),"expected_ticket_revision":1,
        "workspace_revision":workspace,"file":{"local_ref":local_ref,"kind":"file",
            "name":"evidence.txt","size":21,"sha256":digest}});
    if let Some(prior) = prior {
        args["attachment_id"] = prior["id"].clone();
        args["expected_revision"] = prior["revision"].clone();
    }
    args
}

#[tokio::test]
async fn owner_source_reveal_refuses_other_scope_and_unproved_bytes() {
    let h = Harness::new().await;
    let machine = h.machine().await;
    h.bind(&machine, 1).await;
    let metadata = h
        .read(
            "source_execution_get",
            &[("project_id", PROJECT), ("execution_id", "retained-run")],
        )
        .await;
    assert_eq!(metadata["id"], "retained-run");
    assert!(metadata.get("output_path").is_none());
    assert!(metadata.get("working_directory").is_none());

    let args = json!({"task_id":TASK,"execution_id":"retained-run","expected_revision":1,
        "workspace_revision":2,"local_ref":Uuid::new_v4(),"sha256":metadata["output_sha256"]});
    let revealed = h
        .command(REVEAL, PROJECT, args.clone(), Some(&machine))
        .await;
    assert_eq!(revealed["local_ref"], args["local_ref"]);
    assert_eq!(revealed["sha256"], args["sha256"]);
    assert!(revealed.get("path").is_none());
    let mut changed = args.clone();
    changed["expected_revision"] = json!(2);
    h.refused(
        REVEAL,
        PROJECT,
        changed,
        &machine,
        (StatusCode::PRECONDITION_FAILED, "REVISION_CONFLICT"),
    )
    .await;
    let mut changed = args.clone();
    changed["sha256"] = json!(Digest::hash(b"fixture other bytes"));
    h.refused(
        REVEAL,
        PROJECT,
        changed,
        &machine,
        (StatusCode::CONFLICT, "FILE_ACCESS_REQUIRED"),
    )
    .await;
    h.refused(
        REVEAL,
        OTHER_PROJECT,
        args.clone(),
        &machine,
        (StatusCode::CONFLICT, "FILE_ACCESS_REQUIRED"),
    )
    .await;
    h.revoke_machine_grant(&machine).await;
    h.refused(
        REVEAL,
        PROJECT,
        args,
        &machine,
        (StatusCode::CONFLICT, "FILE_ACCESS_REQUIRED"),
    )
    .await;
}
