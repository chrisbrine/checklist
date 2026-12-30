//! CL-1027, review of 28 December 2026: bindings that ended without the owner's revocation,
//! and folders that a binding fits only in part. A bind to the same project works again; no
//! answer depends on who asked before.

use super::binding::{assert_primary, create, fresh, sibling_with};
use super::lasting::{
    Peer, Seen, ask, ask_again, ask_new, bind_at, bound, bound_case, refused, rows,
};
use super::refusals::revoke;
use super::*;

const REUSED: &str = "81:9103000000000000aabbccdf";

async fn sql(case: &Case, statement: &'static str, values: &[&str]) {
    let query = values.iter().fold(sqlx::query(statement), |query, value| {
        query.bind((*value).to_owned())
    });
    query.execute(&case.fixture.pool).await.unwrap();
}

/// Another issuer of the same service with a conversation on its home workspace.
struct Sibling {
    key: Key,
    machine: Credentials,
    home: BrokerBinding,
    session: Credentials,
}

impl Sibling {
    async fn new(case: &Case, provider: &str, all_projects: bool) -> Self {
        let (key, machine, home) = sibling_with(case, provider, all_projects).await;
        let session = enroll(&case.fixture, &machine, &key, &home).await;
        Self {
            key,
            machine,
            home,
            session,
        }
    }

    /// A new conversation asks.
    async fn ask(&self, case: &Case, seen: &Seen, peers: &[Peer<'_>]) -> Value {
        ask(case, &self.machine, &fresh(&self.home), seen, peers).await
    }

    async fn bind(&self, case: &Case, seen: &Seen, project: &str) -> StatusCode {
        let body = seen.body(&self.home, super::binding::bind(project, &self.session));
        case.http.folder(&self.machine, &body).await.0
    }

    async fn enroll(&self, case: &Case, binding: &BrokerBinding) -> Credentials {
        enroll(&case.fixture, &self.machine, &self.key, binding).await
    }
}

/// The issuer goes, or a backup is restored, as `statements` say.
async fn run(case: &Case, statements: &[&'static str]) {
    for &statement in statements {
        sqlx::raw_sql(statement)
            .execute(&case.fixture.pool)
            .await
            .unwrap();
    }
}

fn third() -> Seen {
    let mut seen = Seen::first();
    seen.container = 'c';
    seen
}

/// B1: the owner takes the project from one issuer and its sibling keeps it.
#[checklist_test_pg::pg_test]
async fn an_issuer_without_the_project_works_at_home_while_its_sibling_goes_on() {
    let (case, project) = bound_case("codex", &Seen::first()).await;
    let claude = Sibling::new(&case, "claude", false).await;
    let peers = [(&case.key, &case.machine)];
    let first = bound(&claude.ask(&case, &Seen::first(), &peers).await);
    claude.enroll(&case, &first).await;
    sql(
        &case,
        "UPDATE checklist.project_grants SET generation=generation+1,revoked_at=clock_timestamp()
         WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL",
        &[&project, &claude.machine.issuer_id],
    )
    .await;
    let mut earlier = claude.home.clone();
    earlier.conversation.clone_from(&first.conversation);
    let other = create(&case, "Another project").await;
    for seen in [Seen::first(), Seen::first().recreated(), Seen::first()] {
        let new = fresh(&claude.home);
        let answer = ask(&case, &claude.machine, &new, &seen, &peers).await;
        refused(&answer, "project_closed", false);
        assert_primary(&case, &claude.enroll(&case, &new).await, PROJECT).await;
        let answer = ask(&case, &claude.machine, &earlier, &seen, &peers).await;
        refused(&answer, "project_closed", true);
        bound(&ask_new(&case, &seen).await);
        let status = claude.bind(&case, &seen, &project).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "it lost this project");
        let status = claude.bind(&case, &seen, &other).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "it never had this one");
    }
}

/// The new issuer of the same service, approved for every project, binds after `end`.
async fn binds_its_project_again(end: &[&'static str]) {
    for seen in [Seen::first(), Seen::first().recreated().restarted()] {
        let (case, project) = bound_case("codex", &Seen::first()).await;
        let other = create(&case, "Another project").await;
        run(&case, end).await;
        let stranger = Sibling::new(&case, "gemini", false).await;
        let answer = stranger.ask(&case, &seen, &[]).await;
        refused(&answer, "project_closed", false);
        takes_only(&case, &seen, (&project, &other)).await;
    }
}

/// A new issuer hears that the binding ended and can bind `project`, never `other`.
async fn takes_only(case: &Case, seen: &Seen, (project, other): (&str, &str)) {
    let again = Sibling::new(case, "claude", true).await;
    refused(&again.ask(case, seen, &[]).await, "binding_ended", false);
    let mut replies = Vec::new();
    for target in [other, project, other] {
        replies.push(again.bind(case, seen, target).await);
    }
    let conflict = StatusCode::CONFLICT;
    assert_eq!(replies, [conflict, StatusCode::OK, conflict]);
    let new = bound(&again.ask(case, seen, &[]).await);
    assert_primary(case, &again.enroll(case, &new).await, project).await;
}

const RESTORE: &str = include_str!("../../../checklist-store-backup-records/src/restore.sql");
/// The owner revokes the issuers and pairs them again.
const REPLACED: &[&str] =
    &["UPDATE checklist.issuer_bindings SET revoked_at=clock_timestamp() WHERE kind='machine'"];
/// The owner pairs again after a restore. The test keeps the same owner instead.
const OWNER_AGAIN: &str = "
    UPDATE checklist.issuer_bindings SET revoked_at=NULL WHERE kind='owner_device';
    UPDATE checklist.issuer_keys k SET revoked_at=NULL FROM checklist.issuer_bindings i
        WHERE i.id=k.issuer_id AND i.kind='owner_device';
    UPDATE checklist.auth_tokens SET revoked_at=NULL;
    UPDATE checklist.identity_token_families SET revoked_at=NULL;";

#[checklist_test_pg::pg_test]
async fn a_folder_of_a_restored_backup_takes_a_bind_to_its_own_project() {
    binds_its_project_again(&[RESTORE, OWNER_AGAIN]).await;
}

#[checklist_test_pg::pg_test]
async fn a_folder_of_a_replaced_issuer_takes_a_bind_to_its_own_project() {
    binds_its_project_again(REPLACED).await;
}

/// The owner ends the binding before the restore, or after the issuer was revoked.
#[checklist_test_pg::pg_test]
async fn the_owners_revocation_outlives_a_restore_and_a_replaced_issuer() {
    for before in [&[][..], REPLACED] {
        let (case, project) = bound_case("codex", &Seen::first()).await;
        let stored = rows(&case).await;
        run(&case, before).await;
        let name = stored[0]["root_ref"].as_str().unwrap();
        assert_eq!(revoke(&case, &project, name).await, 1);
        run(&case, &[RESTORE, OWNER_AGAIN]).await;
        let again = Sibling::new(&case, "claude", true).await;
        stays_revoked(&case, &again, &Seen::first(), &project).await;
        stays_revoked(&case, &again, &third(), &project).await;
    }
}

async fn stays_revoked(case: &Case, again: &Sibling, seen: &Seen, project: &str) {
    refused(&again.ask(case, seen, &[]).await, "revoked", false);
    let status = again.bind(case, seen, project).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[checklist_test_pg::pg_test]
async fn a_project_that_was_archived_keeps_its_folder() {
    let archived = "UPDATE checklist.projects SET archived=$2::boolean WHERE id=$1";
    let (case, project) = bound_case("codex", &Seen::first()).await;
    let other = create(&case, "Another project").await;
    let later = Seen::first().recreated();
    sql(&case, archived, &[&project, "true"]).await;
    refused(&ask_new(&case, &later).await, "project_closed", false);
    assert_eq!(
        bind_at(&case, &later, &project).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(bind_at(&case, &later, &other).await.0, StatusCode::CONFLICT);
    sql(&case, archived, &[&project, "false"]).await;
    assert_eq!(bind_at(&case, &later, &project).await.0, StatusCode::OK);
    bound(&ask_new(&case, &later).await);
}

/// N2: the live container's name is no proof when the row has a key and the host reads none.
#[checklist_test_pg::pg_test]
async fn missing_marks_cost_one_bind_in_the_live_container_too() {
    let (case, project) = bound_case("codex", &Seen::first()).await;
    let other = create(&case, "Another project").await;
    let first = bound(&ask_new(&case, &Seen::first()).await);
    enroll(&case.fixture, &case.machine, &case.key, &first).await;
    let missing = Seen::first().with("/marks", Value::Null);
    let before = rows(&case).await;
    refused(&ask_new(&case, &missing).await, "not_recognised", false);
    refused(
        &ask_again(&case, &first, &missing).await,
        "not_recognised",
        true,
    );
    assert_eq!(rows(&case).await, before);
    let old_host = ask_new(&case, &Seen::first().old_host()).await;
    assert_eq!(old_host["binding"]["workspace_id"], first.workspace_id);
    assert_eq!(rows(&case).await, before, "an old host changes no key");

    assert_eq!(
        bind_at(&case, &missing, &other).await.0,
        StatusCode::CONFLICT
    );
    let (status, reply) = bind_at(&case, &missing, &project).await;
    assert_eq!(
        (status, &reply["data"]["lasting"]),
        (StatusCode::OK, &json!(false))
    );
    bound(&ask_new(&case, &missing).await);
    assert!(bound(&ask_again(&case, &first, &missing).await) == first);
    // The marks are back: the same row gets its key again.
    bound(&ask_new(&case, &Seen::first()).await);
    assert_eq!(rows(&case).await, before);
}

async fn ask_times(case: &Case, seen: &Seen, times: usize) {
    for _ in 0..times {
        bound(&ask_new(case, seen).await);
    }
}

/// N3: a proven binding holds its folder, whether somebody asked before or not.
#[checklist_test_pg::pg_test]
async fn a_bind_never_takes_a_proven_folder_from_its_project() {
    for questions in [0, 1] {
        let old = Seen::first().old_host();
        let (case, project) = bound_case("codex", &old).await;
        let other = create(&case, "Another project").await;
        let answer = ask_new(&case, &old).await;
        let first: BrokerBinding = serde_json::from_value(answer["binding"].clone()).unwrap();
        enroll(&case.fixture, &case.machine, &case.key, &first).await;
        let later = Seen::first().recreated();
        ask_times(&case, &later, questions).await;
        let status = bind_at(&case, &later, &other).await.0;
        assert_eq!(status, StatusCode::CONFLICT, "questions: {questions}");
        assert!(bound(&ask_again(&case, &first, &later).await) == first);
        assert_eq!(bind_at(&case, &later, &project).await.0, StatusCode::OK);
        assert_eq!(rows(&case).await.len(), 1);
    }
}

/// A folder replaced the bound one and got its inode number in the live container.
#[checklist_test_pg::pg_test]
async fn a_replaced_folder_with_the_same_inode_takes_a_bind_to_its_own_project() {
    let old = Seen::first().old_host();
    let (case, project) = bound_case("codex", &old).await;
    let answer = ask_new(&case, &old).await;
    let first: BrokerBinding = serde_json::from_value(answer["binding"].clone()).unwrap();
    enroll(&case.fixture, &case.machine, &case.key, &first).await;
    let replaced = Seen::first().with("/marks/born", json!([4_000_000_000_i64, 0]));
    refused(&ask_new(&case, &replaced).await, "not_bound", false);
    assert_eq!(bind_at(&case, &replaced, &project).await.0, StatusCode::OK);
    bound(&ask_new(&case, &replaced).await);
    assert_eq!(rows(&case).await.len(), 1);
}

/// The same, but the sibling bound the new folder. The question must not end in a conflict
/// that the agent reads as "Send it again".
#[checklist_test_pg::pg_test]
async fn a_taken_name_leaves_the_conversation_at_home() {
    let (case, _) = bound_case("codex", &Seen::first()).await;
    let claude = Sibling::new(&case, "claude", true).await;
    let other = create(&case, "Project of the new folder").await;
    let replaced = Seen::first().with("/marks/handle", json!(REUSED));
    assert_eq!(claude.bind(&case, &replaced, &other).await, StatusCode::OK);
    let peers = [(&claude.key, &claude.machine)];
    let new = fresh(&case.binding);
    let answer = ask(&case, &case.machine, &new, &replaced, &peers).await;
    refused(&answer, "not_recognised", false);
    enroll(&case.fixture, &case.machine, &case.key, &new).await;
}

/// N7: one signature of a sibling that holds the binding is enough, whichever it is.
#[checklist_test_pg::pg_test]
async fn any_sibling_with_the_binding_can_sign() {
    let (case, project) = bound_case("codex", &Seen::first()).await;
    let claude = Sibling::new(&case, "claude", false).await;
    let codex = [(&case.key, &case.machine)];
    bound(&claude.ask(&case, &Seen::first(), &codex).await);
    let gemini = Sibling::new(&case, "gemini", true).await;
    for peers in [[(&claude.key, &claude.machine)], codex] {
        bound(&gemini.ask(&case, &Seen::first(), &peers).await);
        // The next round asks as a new issuer again.
        sql(
            &case,
            "WITH row AS (DELETE FROM checklist.identity_workspace_capabilities WHERE workspace_id IN
                 (SELECT id FROM checklist.workspace_grants WHERE machine_id=$1 AND project_id=$2) RETURNING 1)
             SELECT count(*) FROM row",
            &[&gemini.machine.issuer_id, &project],
        )
        .await;
        sql(
            &case,
            "DELETE FROM checklist.workspace_grants WHERE machine_id=$1 AND project_id=$2",
            &[&gemini.machine.issuer_id, &project],
        )
        .await;
    }
    let unsigned = Seen::first().body(&fresh(&gemini.home), Value::Null);
    let status = case.http.folder(&gemini.machine, &unsigned).await.0;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
