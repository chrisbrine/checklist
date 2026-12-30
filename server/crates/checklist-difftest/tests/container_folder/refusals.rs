//! CL-1027: what must not inherit a folder binding, and what stays refused.

use super::binding::{PATH, REVOKE, assert_primary, create, fresh, sibling_with};
use super::lasting::{
    Seen, ask, ask_again, ask_new, bind_at, bound, bound_case, refused, rows, sign,
};
use super::*;

/// Folders that differ from the bound one in a single fact.
fn other_folders() -> Vec<(Seen, &'static str)> {
    let later = || Seen::first().recreated().restarted();
    vec![
        (
            later().with("/marks/host", json!("22".repeat(32))),
            "another machine",
        ),
        (
            later().with("/service", json!("agent-claude-1")),
            "another container service",
        ),
        (
            later().with("/marks/filesystem", json!("other-fs")),
            "another file system",
        ),
        (
            later().with("/marks/handle", json!("81:9203000000000000aabbccdd")),
            "a replaced folder",
        ),
        (
            later().with("/marks/handle", json!("81:9103000000000000aabbccdf")),
            "a reused inode",
        ),
        (
            later().with("/marks/born", json!([1_700_000_001, 5])),
            "a reused inode and generation",
        ),
        // The same container and the same inode number: today's name alone would accept it.
        (
            Seen::first().with("/marks/handle", json!("81:9103000000000000aabbccdf")),
            "a reused inode in the live container",
        ),
    ]
}

#[checklist_test_pg::pg_test]
async fn another_folder_service_or_machine_does_not_inherit_the_binding() {
    let (case, _) = bound_case("codex", &Seen::first()).await;
    let first = bound(&ask_new(&case, &Seen::first()).await);
    enroll(&case.fixture, &case.machine, &case.key, &first).await;
    let before = rows(&case).await;
    for (seen, reason) in other_folders() {
        let new = ask_new(&case, &seen).await;
        assert_eq!(
            (&new["state"], &new["binding"]),
            (&json!("not_recognised"), &Value::Null),
            "{reason}"
        );
        let old = ask_again(&case, &first, &seen).await;
        assert_eq!(
            (&old["conversation_stopped"], &old["binding"]),
            (&json!(true), &Value::Null),
            "{reason}"
        );
        assert_eq!(rows(&case).await, before, "{reason}");
    }
}

#[checklist_test_pg::pg_test]
async fn an_issuer_needs_the_signature_of_the_issuer_that_holds_the_binding() {
    let (case, _) = bound_case("codex", &Seen::first()).await;
    let (key, machine, fallback) = sibling_with(&case, "claude", false).await;
    let later = Seen::first().recreated();
    let asks = fresh(&fallback);
    let mut body = later.body(&asks, Value::Null);
    assert_eq!(
        case.http.folder(&machine, &body).await.0,
        StatusCode::FORBIDDEN,
        "no signature"
    );
    sign(&case, &machine, &[(&key, &case.machine)], &mut body);
    assert_eq!(
        case.http.folder(&machine, &body).await.0,
        StatusCode::FORBIDDEN,
        "signed by itself"
    );
    // A signature for another folder, or one that does not cover the marks, proves nothing.
    let mut other = later
        .clone()
        .with("/marks/handle", json!("81:9203000000000000aabbccdd"))
        .body(&asks, Value::Null);
    sign(&case, &machine, &[(&case.key, &case.machine)], &mut other);
    body["peers"] = other["peers"].take();
    assert_eq!(
        case.http.folder(&machine, &body).await.0,
        StatusCode::FORBIDDEN,
        "another folder"
    );
    let mut plain = later.clone().old_host().body(&asks, Value::Null);
    sign(&case, &machine, &[(&case.key, &case.machine)], &mut plain);
    body["peers"] = plain["peers"].take();
    assert_eq!(
        case.http.folder(&machine, &body).await.0,
        StatusCode::FORBIDDEN,
        "without the marks"
    );
    assert_eq!(rows(&case).await.len(), 1);
}

#[checklist_test_pg::pg_test]
async fn a_moved_folder_needs_a_bind_and_never_takes_the_project_of_its_new_path() {
    let (case, project) = bound_case("codex", &Seen::first()).await;
    let other = create(&case, "Project of the other path").await;
    let mut there = Seen::first().with("/marks/handle", json!("81:9203000000000000aabbccdd"));
    there.path = "/workspaces/other-folder";
    there.identity.1 += 1;
    assert_eq!(bind_at(&case, &there, &other).await.0, StatusCode::OK);
    // The key fits the first project and the path fits the second.
    let mut moved = Seen::first().recreated();
    moved.path = there.path;
    refused(&ask_new(&case, &moved).await, "not_recognised", false);
    assert_eq!(bind_at(&case, &moved, &other).await.0, StatusCode::CONFLICT);
    // Its own project may bind it again: the row follows the folder.
    assert_eq!(bind_at(&case, &moved, &project).await.0, StatusCode::OK);
    let binding = bound(&ask_new(&case, &moved).await);
    assert_primary(
        &case,
        &enroll(&case.fixture, &case.machine, &case.key, &binding).await,
        &project,
    )
    .await;
    assert_eq!(rows(&case).await.len(), 2);
}

#[checklist_test_pg::pg_test]
async fn one_key_for_two_projects_is_refused_for_everyone() {
    let (case, project) = bound_case("codex", &Seen::first()).await;
    let first = bound(&ask_new(&case, &Seen::first()).await);
    enroll(&case.fixture, &case.machine, &case.key, &first).await;
    let other = create(&case, "Second project").await;
    let mut elsewhere = Seen::first().with("/marks/handle", json!("81:9203000000000000aabbccdd"));
    elsewhere.path = "/workspaces/elsewhere";
    elsewhere.identity.1 += 1;
    assert_eq!(bind_at(&case, &elsewhere, &other).await.0, StatusCode::OK);
    // The server never writes this state itself.
    sqlx::query(
        "UPDATE checklist.workspace_grants w SET folder_key=f.folder_key,folder_path=f.folder_path
         FROM checklist.workspace_grants f
         WHERE f.project_id=$1 AND w.project_id=$2 AND f.folder_key IS NOT NULL",
    )
    .bind(&project)
    .bind(&other)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    for seen in [Seen::first(), Seen::first().recreated().restarted()] {
        refused(&ask_new(&case, &seen).await, "ambiguous", false);
        refused(&ask_again(&case, &first, &seen).await, "ambiguous", true);
        assert_eq!(
            bind_at(&case, &seen, &project).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(bind_at(&case, &seen, &other).await.0, StatusCode::CONFLICT);
    }
}

/// Two old bindings of one folder to different projects, both proven: no order decides.
#[checklist_test_pg::pg_test]
async fn old_bindings_of_two_projects_wait_for_an_explicit_bind() {
    let old = Seen::first().old_host();
    let (case, project) = bound_case("codex", &old).await;
    let other = create(&case, "Bound in the next container").await;
    assert_eq!(
        bind_at(&case, &old.clone().recreated(), &other).await.0,
        StatusCode::OK
    );
    let mut third = Seen::first();
    third.container = 'c';
    let mut conversations = Vec::new();
    for seen in [old.clone(), old.clone().recreated()] {
        let answer = ask_new(&case, &seen).await;
        let binding: BrokerBinding = serde_json::from_value(answer["binding"].clone()).unwrap();
        enroll(&case.fixture, &case.machine, &case.key, &binding).await;
        conversations.push(binding);
    }
    refused(&ask_new(&case, &third).await, "ambiguous", false);
    assert_eq!(bind_at(&case, &third, &project).await.0, StatusCode::OK);
    let new = bound(&ask_new(&case, &third).await);
    assert_primary(
        &case,
        &enroll(&case.fixture, &case.machine, &case.key, &new).await,
        &project,
    )
    .await;
    bound(&ask_again(&case, &conversations[0], &third).await);
    refused(
        &ask_again(&case, &conversations[1], &third).await,
        "bound_for_new_conversations",
        true,
    );
    assert_eq!(rows(&case).await.len(), 2, "no third row");
}

pub(super) async fn revoke(case: &Case, project: &str, name: &str) -> Value {
    let args = json!({"project_id":project,"root_ref":name});
    let path = format!("/v1/auth/container-workspaces/{name}/revoke");
    let (status, reply) = case
        .http
        .signed(
            &case.fixture,
            &path,
            REVOKE,
            &args,
            &json!({"project_id":project}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply["data"]["revoked_grants"].clone()
}

/// Neither a new conversation of this issuer nor the one that enrolled gets the folder.
async fn stays_revoked(
    case: &Case,
    (machine, home): (&Credentials, &BrokerBinding),
    enrolled: &BrokerBinding,
    seen: &Seen,
) {
    let peers = [(&case.key, &case.machine)];
    let new = ask(case, machine, &fresh(home), seen, &peers).await;
    refused(&new, "revoked", false);
    let mut conversation = home.clone();
    conversation.conversation.clone_from(&enrolled.conversation);
    let old = ask(case, machine, &conversation, seen, &peers).await;
    refused(&old, "revoked", true);
}

#[checklist_test_pg::pg_test]
async fn a_revoked_key_blocks_every_issuer_binding_and_conversation_for_good() {
    let (case, project) = bound_case("codex", &Seen::first()).await;
    let other = create(&case, "Another project").await;
    let (key, machine, fallback) = sibling_with(&case, "claude", false).await;
    let peers = [(&case.key, &case.machine)];
    let codex = bound(&ask_new(&case, &Seen::first()).await);
    enroll(&case.fixture, &case.machine, &case.key, &codex).await;
    // Claude attached in the next container, so its row has another name and the same key.
    let next = Seen::first().recreated();
    let claude = bound(&ask(&case, &machine, &fresh(&fallback), &next, &peers).await);
    let session = enroll(&case.fixture, &machine, &key, &claude).await;
    assert_ne!(claude.root_ref, codex.root_ref);
    assert_eq!(
        revoke(&case, &project, &codex.root_ref).await,
        2,
        "one revocation ends both rows"
    );
    assert_eq!(
        case.http
            .get(&session, "/v1/queries/project_resolve")
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );

    let unmarked = next.clone().restarted().with("/marks", Value::Null);
    for seen in [Seen::first(), next.clone(), next.restarted(), unmarked] {
        stays_revoked(&case, (&case.machine, &case.binding), &codex, &seen).await;
        stays_revoked(&case, (&machine, &fallback), &claude, &seen).await;
        // The project's grant ended with the binding, and no other project gets the folder.
        assert_eq!(
            bind_at(&case, &seen, &project).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(bind_at(&case, &seen, &other).await.0, StatusCode::CONFLICT);
    }
}

/// The owner revoked before the upgrade, so no key was stored with the revoked row. The
/// sibling's own old row must not bring the folder back.
#[checklist_test_pg::pg_test]
async fn a_revocation_from_before_the_upgrade_blocks_the_folder_too() {
    let old = Seen::first().old_host();
    let (case, project) = bound_case("codex", &old).await;
    let (key, machine, fallback) = sibling_with(&case, "claude", false).await;
    let peers = [(&case.key, &case.machine)];
    // Claude's row comes from another container, so the revocation by name misses it.
    assert_eq!(
        bind_at(&case, &old.clone().recreated(), &project).await.0,
        StatusCode::OK
    );
    let answer = ask(
        &case,
        &machine,
        &fresh(&fallback),
        &old.clone().recreated(),
        &peers,
    )
    .await;
    let claude: BrokerBinding = serde_json::from_value(answer["binding"].clone()).unwrap();
    enroll(&case.fixture, &machine, &key, &claude).await;
    let first: String = sqlx::query_scalar(
        "SELECT root_ref::text FROM checklist.workspace_grants WHERE machine_id=$1 AND root_ref LIKE 'container-folder:%' AND root_ref<>$2",
    )
    .bind(&case.machine.issuer_id)
    .bind(&claude.root_ref)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(revoke(&case, &project, &first).await, 1);
    let mut third = Seen::first();
    third.container = 'c';
    for (machine, home) in [(&case.machine, &case.binding), (&machine, &fallback)] {
        refused(
            &ask(&case, machine, &fresh(home), &third, &peers).await,
            "revoked",
            false,
        );
    }
    let mut conversation = fallback.clone();
    conversation.conversation.clone_from(&claude.conversation);
    refused(
        &ask(&case, &machine, &conversation, &third, &peers).await,
        "revoked",
        true,
    );
    let other = create(&case, "Another project").await;
    assert_eq!(bind_at(&case, &third, &other).await.0, StatusCode::CONFLICT);
}

#[checklist_test_pg::pg_test]
async fn an_ended_or_revoked_conversation_does_not_come_back() {
    let later = Seen::first().recreated();
    for end in [
        "UPDATE checklist.sessions SET state='ended',ended_at=clock_timestamp() WHERE id=$1",
        "UPDATE checklist.issuer_bindings SET revoked_at=clock_timestamp() WHERE id=$1",
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE issuer_id=$1",
    ] {
        let (case, _) = bound_case("codex", &Seen::first()).await;
        let binding = bound(&ask_new(&case, &Seen::first()).await);
        let session = enroll(&case.fixture, &case.machine, &case.key, &binding).await;
        sqlx::query(end)
            .bind(&session.issuer_id)
            .execute(&case.fixture.pool)
            .await
            .unwrap();
        let answer = ask_again(&case, &binding, &later).await;
        refused(&answer, "conversation_ended", true);
        bound(&ask_new(&case, &later).await);
    }
}

/// The conversation that binds the folder stays on its home workspace, as before.
#[checklist_test_pg::pg_test]
async fn a_home_conversation_stays_at_home_and_hears_of_the_binding() {
    let (case, _) = bound_case("codex", &Seen::first()).await;
    let answer = ask(&case, &case.machine, &case.binding, &Seen::first(), &[]).await;
    refused(&answer, "bound_for_new_conversations", false);
    let (_, resolved) = case
        .http
        .get(&case.root, "/v1/queries/project_resolve")
        .await;
    assert_eq!(
        (
            &resolved["data"]["binding_source"],
            &resolved["data"]["home_project_id"]
        ),
        (&json!("home"), &json!(PROJECT))
    );
    assert_eq!(rows(&case).await[0]["folder_path"], PATH);
}

#[checklist_test_pg::pg_test]
async fn a_folder_of_an_archived_project_is_closed() {
    let (case, project) = bound_case("codex", &Seen::first()).await;
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(&project)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    let later = Seen::first().recreated();
    refused(&ask_new(&case, &later).await, "project_closed", false);
}
