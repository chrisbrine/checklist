//! Owner-signed edits to the roster identity of an already enrolled machine.

#[path = "fixture.rs"]
mod fixture;
pub(crate) use checklist_difftest_support::identity as identity_fixture;

use fixture::{CASE_A, CASE_B, Fixture, HostEdit};
use identity_fixture::{OWNER_ID, sign_command};
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn existing_host_association_and_rename_change_only_display() {
    let fixture = Fixture::new().await;
    let before = fixture.authority_digest().await;
    let shared = Uuid::new_v4();
    let separate = Uuid::new_v4();
    assert_eq!(fixture.host_count().await, 2);
    associate_shared(&fixture, shared).await;
    assert_eq!(fixture.host_count().await, 1);
    assert_host(&fixture, "a", shared, "Shared Room").await;
    assert_host(&fixture, "b", shared, "Shared Room").await;
    move_and_rename(&fixture, shared, separate).await;
    assert_eq!(fixture.host_count().await, 2);
    assert_host(&fixture, "a", separate, "Separate Room").await;
    assert_host(&fixture, "b", shared, "Renamed Room").await;
    assert!(
        fixture.overview("a").await["work"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1)
    );
    assert_eq!(fixture.authority_digest().await, before);
}

async fn associate_shared(fixture: &Fixture, shared: Uuid) {
    let edit = HostEdit::associate(CASE_A, shared, "Shared Room");
    let signed = sign_command(&fixture.identity, edit.method, None, &edit.args).await;
    let first = fixture
        .signed(&edit, &signed, fixture.owner())
        .await
        .success();
    check_association(&first, CASE_A, shared, None, "Shared Room", true);
    let replay = fixture
        .signed(&edit, &signed, fixture.owner())
        .await
        .success();
    assert_eq!(replay["data"], first["data"]);
    let duplicate = fixture.owner_edit(&edit).await.success();
    check_association(
        &duplicate,
        CASE_A,
        shared,
        Some(shared),
        "Shared Room",
        false,
    );
    let second = fixture
        .owner_edit(&HostEdit::associate(CASE_B, shared, "Shared Room"))
        .await
        .success();
    check_association(&second, CASE_B, shared, None, "Shared Room", true);
    assert_eq!(fixture.history().await.len(), 2);
}

async fn move_and_rename(fixture: &Fixture, shared: Uuid, separate: Uuid) {
    let reassociate = HostEdit::associate(CASE_A, separate, "Separate Room");
    let reply = fixture.owner_edit(&reassociate).await.success();
    check_association(
        &reply,
        CASE_A,
        separate,
        Some(shared),
        "Separate Room",
        true,
    );
    let rename = HostEdit::rename(shared, "Renamed Room");
    let signed = sign_command(&fixture.identity, rename.method, None, &rename.args).await;
    fixture
        .signed(
            &HostEdit::rename(separate, "Renamed Room"),
            &signed,
            fixture.owner(),
        )
        .await
        .refused(StatusCode::FORBIDDEN, "OWNER_PROOF_REFUSED");
    let replacement = fixture
        .signed(&rename, &signed, fixture.owner())
        .await
        .success();
    assert_eq!(replacement["data"]["changed"], true);
    assert_eq!(replacement["data"]["previous_name"], "Shared Room");
    assert_eq!(
        replacement["data"]["host"],
        json!({"computer_id":shared,"name":"Renamed Room","platform":"linux"})
    );
    assert_eq!(
        fixture.owner_edit(&rename).await.success()["data"]["changed"],
        false
    );
    check_history(fixture, shared, separate).await;
}

async fn assert_host(fixture: &Fixture, session: &str, id: Uuid, name: &str) {
    let computer = &fixture.overview(session).await["computer"];
    assert_eq!(computer["computer_id"], json!(id));
    assert_eq!(computer["name"], name);
    assert_eq!(computer["name_source"], "reported");
    assert_eq!(computer["platform"], "linux");
}

fn check_association(
    reply: &Value,
    issuer: &str,
    host: Uuid,
    prior: Option<Uuid>,
    name: &str,
    changed: bool,
) {
    assert_eq!(reply["data"]["issuer_id"], issuer);
    assert_eq!(
        reply["data"]["host"],
        json!({"computer_id":host,"name":name,"platform":"linux"})
    );
    assert_eq!(reply["data"]["previous_computer_id"], json!(prior));
    assert_eq!(reply["data"]["changed"], changed);
}

async fn check_history(fixture: &Fixture, shared: Uuid, separate: Uuid) {
    let history = fixture.history().await;
    assert_eq!(history.len(), 4);
    let move_row = history
        .iter()
        .find(|row| row["computer_id"] == json!(separate))
        .unwrap();
    assert_eq!(move_row["issuer_id"], CASE_A);
    assert_eq!(move_row["previous_computer_id"], json!(shared));
    assert!(move_row["owner_proof_id"].is_string());
    let rename = history
        .iter()
        .find(|row| row["issuer_id"].is_null())
        .unwrap();
    assert_eq!(rename["computer_id"], json!(shared));
    assert_eq!(rename["previous_name"], "Shared Room");
    assert_eq!(rename["name"], "Renamed Room");
    assert!(rename["owner_proof_id"].is_string());
}

#[checklist_test_pg::pg_test]
async fn existing_host_edits_require_current_exact_owner_authority() {
    let fixture = Fixture::new().await;
    let host = Uuid::new_v4();
    refuse_untrusted_edits(&fixture, host).await;
    let valid = HostEdit::associate(CASE_A, host, "Shared Room");
    fixture.owner_edit(&valid).await.success();
    assert_placement_refusals(&fixture, host).await;
    assert_host(&fixture, "a", host, "Shared Room").await;
    assert_eq!(fixture.history().await.len(), 1);
}

async fn refuse_untrusted_edits(fixture: &Fixture, host: Uuid) {
    let signed_a = HostEdit::associate(CASE_A, host, "Shared Room");
    let signed = sign_command(&fixture.identity, signed_a.method, None, &signed_a.args).await;
    let wrong_target = HostEdit::associate(CASE_B, host, "Shared Room");
    fixture
        .signed(&wrong_target, &signed, fixture.owner())
        .await
        .refused(StatusCode::FORBIDDEN, "OWNER_PROOF_REFUSED");
    let wrong_name = HostEdit::associate(CASE_A, host, "Altered Room");
    fixture
        .signed(&wrong_name, &signed, fixture.owner())
        .await
        .refused(StatusCode::FORBIDDEN, "OWNER_PROOF_REFUSED");
    fixture
        .signed(&signed_a, &signed, fixture.worker())
        .await
        .refused_status(StatusCode::FORBIDDEN);
    let rename = HostEdit::rename(host, "Changed");
    let wrong_method = sign_command(&fixture.identity, signed_a.method, None, &rename.args).await;
    fixture
        .signed(&rename, &wrong_method, fixture.owner())
        .await
        .refused(StatusCode::FORBIDDEN, "OWNER_PROOF_REFUSED");
    assert!(fixture.history().await.is_empty());
}

async fn assert_placement_refusals(fixture: &Fixture, host: Uuid) {
    let nonmachine = HostEdit::associate(OWNER_ID, host, "Shared Room");
    fixture
        .owner_edit(&nonmachine)
        .await
        .refused_status(StatusCode::FORBIDDEN);
    fixture
        .owner_edit(&HostEdit::rename(Uuid::new_v4(), "Absent"))
        .await
        .refused(StatusCode::NOT_FOUND, "NOT_FOUND");
    let mut wrong_os = HostEdit::associate(CASE_B, host, "Shared Room");
    wrong_os.body["host"]["platform"] = json!("macos");
    wrong_os.args["host"]["platform"] = json!("macos");
    fixture
        .owner_edit(&wrong_os)
        .await
        .refused_status(StatusCode::CONFLICT);
    fixture
        .owner_edit(&HostEdit::revoke(CASE_B))
        .await
        .success();
    fixture
        .owner_edit(&HostEdit::associate(CASE_B, host, "Shared Room"))
        .await
        .refused_status(StatusCode::FORBIDDEN);
}
