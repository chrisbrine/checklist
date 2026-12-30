//! CL-1027: a bound folder keeps its project after the agent container was recreated and
//! after a restart, also for bindings and conversations from before the upgrade.

use super::binding::{PATH, assert_primary, bind, create, fresh, issuer, sibling_with};
use super::*;
use checklist_container_folder::ContainerWorkspace;
use checklist_domain::identity::Installation;

/// What a host sees of the folder at one moment.
#[derive(Clone)]
pub(super) struct Seen {
    pub(super) container: char,
    pub(super) path: &'static str,
    /// Device and inode.
    pub(super) identity: (u64, u64),
    /// `None` for a host from before CL-1027.
    pub(super) lasting: Option<Value>,
}

impl Seen {
    pub(super) fn first() -> Self {
        Self {
            container: 'a',
            path: PATH,
            identity: (7, 913),
            lasting: Some(json!({"service":"t3code","marks":{
                "host":"11".repeat(32),"filesystem":"fixture-fs","handle":"81:9103000000000000aabbccdd","born":[1_700_000_000,5]
            }})),
        }
    }

    pub(super) fn recreated(mut self) -> Self {
        self.container = 'b';
        self
    }

    pub(super) fn restarted(mut self) -> Self {
        self.identity.0 += 1;
        self
    }

    pub(super) fn old_host(mut self) -> Self {
        self.lasting = None;
        self
    }

    /// Change one lasting fact, for example `/marks/handle`.
    pub(super) fn with(mut self, pointer: &str, value: Value) -> Self {
        let lasting = self.lasting.as_mut().unwrap();
        *lasting.pointer_mut(pointer).unwrap() = value;
        self
    }

    pub(super) fn body(&self, fallback: &BrokerBinding, bind: Value) -> Value {
        let mut folder = json!({"path":self.path,"identity":self.identity,"container":self.container.to_string().repeat(64)});
        if let Some(lasting) = &self.lasting {
            folder["lasting"] = lasting.clone();
        }
        json!({"fallback":fallback,"folder":folder,"bind":bind})
    }
}

pub(super) type Peer<'a> = (&'a Key, &'a Credentials);

pub(super) fn sign(case: &Case, recipient: &Credentials, peers: &[Peer<'_>], body: &mut Value) {
    let id = case.fixture.store.identity();
    let installation = Installation {
        server_id: id.server_id,
        incarnation: id.incarnation,
    };
    let request: ContainerWorkspace = serde_json::from_value(body.clone()).unwrap();
    let signed = peers.iter().map(|(key, peer)| {
        let payload = request.peer_payload(installation, issuer(peer), issuer(recipient)).unwrap();
        json!({"issuer":peer.issuer_id,"signature":key.sign_bytes(&serde_jcs::to_vec(&payload).unwrap())})
    });
    body["peers"] = signed.collect();
}

/// The server's answer for `fallback`'s conversation in the folder.
pub(super) async fn ask(
    case: &Case,
    machine: &Credentials,
    fallback: &BrokerBinding,
    seen: &Seen,
    peers: &[Peer<'_>],
) -> Value {
    let mut body = seen.body(fallback, Value::Null);
    sign(case, machine, peers, &mut body);
    let (status, reply) = case.http.folder(machine, &body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply["data"].clone()
}

/// A new conversation of the issuer that bound the folder asks.
pub(super) async fn ask_new(case: &Case, seen: &Seen) -> Value {
    ask(case, &case.machine, &fresh(&case.binding), seen, &[]).await
}

/// The conversation that enrolled with `binding` asks again.
pub(super) async fn ask_again(case: &Case, binding: &BrokerBinding, seen: &Seen) -> Value {
    let fallback = same_conversation(case, binding);
    ask(case, &case.machine, &fallback, seen, &[]).await
}

pub(super) fn bound(answer: &Value) -> BrokerBinding {
    assert_eq!(
        (&answer["state"], &answer["conversation_stopped"]),
        (&json!("bound"), &json!(false)),
        "{answer}"
    );
    serde_json::from_value(answer["binding"].clone()).unwrap()
}

pub(super) fn refused(answer: &Value, state: &str, conversation_stopped: bool) {
    assert_eq!(
        answer,
        &json!({"state":state,"conversation_stopped":conversation_stopped,"binding":null})
    );
}

pub(super) async fn bind_at(case: &Case, seen: &Seen, project: &str) -> (StatusCode, Value) {
    case.http
        .folder(
            &case.machine,
            &seen.body(&case.binding, bind(project, &case.root)),
        )
        .await
}

/// A folder of a new project, bound as `seen` shows it.
pub(super) async fn bound_case(provider: &str, seen: &Seen) -> (Case, String) {
    let case = Case::new(provider, false, false).await;
    let project = create(&case, "Lasting folder").await;
    allow_every_provider(&case, &project).await;
    let (status, reply) = bind_at(&case, seen, &project).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    (case, project)
}

/// A new project allows Codex and Claude. Gemini needs the owner's setting for its claims.
async fn allow_every_provider(case: &Case, project: &str) {
    sqlx::query(
        "UPDATE checklist.projects SET details=jsonb_set(details,'{policy}',
             (details->'policy')-'roles' || '{\"allowed_providers\":[\"codex\",\"claude\",\"gemini\"]}')
         WHERE id=$1",
    )
    .bind(project)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
}

/// Every stored folder binding: ID, issuer, name, fingerprint, key and path.
pub(super) async fn rows(case: &Case) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT to_jsonb(w) FROM checklist.workspace_grants w
         WHERE root_ref LIKE 'container-folder:%' ORDER BY id",
    )
    .fetch_all(&case.fixture.pool)
    .await
    .unwrap()
}

/// Enroll a new conversation as a host from before CL-1027 does.
async fn enroll_before_upgrade(case: &Case) -> (BrokerBinding, Credentials) {
    let answer = ask(
        case,
        &case.machine,
        &fresh(&case.binding),
        &Seen::first().old_host(),
        &[],
    )
    .await;
    let binding: BrokerBinding = serde_json::from_value(answer["binding"].clone()).unwrap();
    let session = enroll(&case.fixture, &case.machine, &case.key, &binding).await;
    (binding, session)
}

/// The fallback that the host sends for a conversation it already enrolled in the folder.
pub(super) fn same_conversation(case: &Case, enrolled: &BrokerBinding) -> BrokerBinding {
    let mut fallback = case.binding.clone();
    fallback.conversation.clone_from(&enrolled.conversation);
    fallback
}

/// A new conversation enrolls with the project and claims there. Captures and reservations
/// rest on the claim's workspace: the folder's own project.
async fn works_in_folder(case: &Case, project: &str, seen: &Seen, task: &str) {
    let binding = bound(&ask_new(case, seen).await);
    let worker = enroll(&case.fixture, &case.machine, &case.key, &binding).await;
    assert_primary(case, &worker, project).await;
    let (_, resolved) = case.http.get(&worker, "/v1/queries/project_resolve").await;
    assert_eq!(resolved["data"]["binding_source"], "folder", "{resolved}");
    let claim = claim(case, project, &worker, task).await;
    let path = format!("/v1/projects/{project}/tickets/{task}?source_attempt=true");
    let (_, ticket) = case.http.get(&worker, &path).await;
    assert_eq!(
        ticket["data"]["source_attempt"],
        json!({"id":claim["id"],"project_id":project,"workspace_id":binding.workspace_id,"workspace_project_id":project})
    );
}

#[checklist_test_pg::pg_test]
async fn new_conversations_keep_the_project_after_a_recreation_and_a_restart() {
    for provider in ["codex", "claude", "gemini"] {
        let (case, project) = bound_case(provider, &Seen::first()).await;
        let stored = rows(&case).await;
        assert_eq!(stored.len(), 1, "{provider}: {stored:?}");
        let (recreated, restarted) = (Seen::first().recreated(), Seen::first().restarted());
        works_in_folder(&case, &project, &recreated, "after-recreation").await;
        works_in_folder(&case, &project, &restarted, "after-restart").await;
        works_in_folder(&case, &project, &recreated.restarted(), "after-both").await;
        assert_eq!(rows(&case).await, stored, "{provider}: no row changed");
    }
}

#[checklist_test_pg::pg_test]
async fn sibling_issuers_of_the_same_service_find_the_folder_after_both_changes() {
    let (case, project) = bound_case("codex", &Seen::first()).await;
    let later = Seen::first().recreated().restarted();
    for provider in ["claude", "gemini"] {
        let (key, machine, fallback) = sibling_with(&case, provider, false).await;
        let peers = [(&case.key, &case.machine)];
        let binding = bound(&ask(&case, &machine, &fresh(&fallback), &later, &peers).await);
        let worker = enroll(&case.fixture, &machine, &key, &binding).await;
        assert_primary(&case, &worker, &project).await;
    }
    assert_eq!(rows(&case).await.len(), 3, "one row for each issuer");
}

#[checklist_test_pg::pg_test]
async fn a_conversation_goes_on_after_a_recreation_and_a_restart() {
    let (case, project) = bound_case("codex", &Seen::first()).await;
    let first = bound(&ask_new(&case, &Seen::first()).await);
    let worker = enroll(&case.fixture, &case.machine, &case.key, &first).await;
    let later = Seen::first().recreated().restarted();
    let again = bound(&ask_again(&case, &first, &later).await);
    assert!(
        again == first,
        "the same binding, so the server accepts the re-enrollment"
    );
    let resumed = enroll(&case.fixture, &case.machine, &case.key, &again).await;
    assert_eq!(resumed.issuer_id, worker.issuer_id);
    assert_primary(&case, &resumed, &project).await;
}

/// Both faults as they were, and still are for a host from before CL-1027: a new
/// conversation loses the project, and an enrolled one cannot enroll again at all.
#[checklist_test_pg::pg_test]
async fn an_old_host_keeps_the_docker_id_rule() {
    let old = Seen::first().old_host();
    let (case, _) = bound_case("codex", &old).await;
    let (binding, _) = enroll_before_upgrade(&case).await;
    let recreated = old.clone().recreated();
    assert!(ask_new(&case, &recreated).await.is_null());
    let fallback = same_conversation(&case, &binding);
    assert!(
        ask(&case, &case.machine, &fallback, &recreated, &[])
            .await
            .is_null()
    );
    assert!(
        !enrolls(&case, &fallback).await,
        "the host can only offer its home workspace"
    );
}

async fn enrolls(case: &Case, binding: &BrokerBinding) -> bool {
    let token = &case.machine.access_token;
    let mut envelope = host_attestation::challenge(&case.fixture.service, token, binding)
        .await
        .unwrap()
        .envelope;
    envelope.command_id = Uuid::new_v4();
    let request = AgentEnroll {
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        binding: binding.clone(),
        signature: case.key.sign(&envelope),
    };
    host_attestation::enroll(&case.fixture.service, token, request)
        .await
        .is_ok()
}

#[checklist_test_pg::pg_test]
async fn a_binding_from_before_the_upgrade_gets_its_key_without_a_new_bind() {
    for later in [Seen::first(), Seen::first().recreated()] {
        let (case, project) = bound_case("codex", &Seen::first().old_host()).await;
        let (binding, session) = enroll_before_upgrade(&case).await;
        let before = rows(&case).await;

        // The old conversation goes on in its own session, and a new one enrolls beside it.
        let again = bound(&ask_again(&case, &binding, &later).await);
        assert!(again == binding);
        let resumed = enroll(&case.fixture, &case.machine, &case.key, &again).await;
        assert_eq!(resumed.issuer_id, session.issuer_id);
        let new = bound(&ask_new(&case, &later).await);
        assert_primary(
            &case,
            &enroll(&case.fixture, &case.machine, &case.key, &new).await,
            &project,
        )
        .await;

        // Only the two new columns changed, so a rolled back host still finds the binding.
        let mut after = rows(&case).await;
        assert!(
            after[0]["folder_key"]
                .as_str()
                .is_some_and(|key| key.starts_with("folder-key:"))
        );
        assert_eq!(after[0]["folder_path"], PATH);
        after[0]["folder_key"] = Value::Null;
        after[0]["folder_path"] = Value::Null;
        assert_eq!(after, before);
        enroll_before_upgrade(&case).await;

        // From now on the key alone is enough.
        let restarted = later.recreated().restarted();
        bound(&ask_new(&case, &restarted).await);
    }
}

#[checklist_test_pg::pg_test]
async fn an_old_binding_without_a_full_proof_stays_as_it_is() {
    let later = || Seen::first().recreated();
    let born_now = json!([4_000_000_000_i64, 0]);
    let mut moved = later();
    moved.path = "/workspaces/another-name";
    let mut inode = later();
    inode.identity.1 += 1;
    let (case, _) = bound_case("codex", &Seen::first().old_host()).await;
    // Without any conversation, nothing shows when the binding was made.
    refused(&ask_new(&case, &later()).await, "not_bound", false);
    let (binding, _) = enroll_before_upgrade(&case).await;
    let before = rows(&case).await;
    for (seen, reason) in [
        (moved, "another path"),
        (inode, "another inode"),
        (later().restarted(), "another device"),
        (
            later().with("/marks/born", born_now.clone()),
            "born after the first conversation",
        ),
        (later().with("/marks", Value::Null), "no marks"),
        (
            Seen::first().with("/marks/born", born_now),
            "the same container, but a reused inode",
        ),
    ] {
        refused(&ask_new(&case, &seen).await, "not_bound", false);
        let old = ask_again(&case, &binding, &seen).await;
        refused(&old, "not_bound", true);
        assert_eq!(rows(&case).await, before, "{reason}");
    }
}

#[checklist_test_pg::pg_test]
async fn a_folder_without_lasting_marks_keeps_the_docker_id_rule() {
    let plain = Seen::first().with("/marks", Value::Null);
    let (case, _) = bound_case("codex", &plain).await;
    bound(&ask_new(&case, &plain).await);
    let recreated = plain.recreated();
    refused(&ask_new(&case, &recreated).await, "not_bound", false);
}

/// The wrong assumption that nobody could measure: a generation that changes at a restart,
/// or marks that are missing then, cost one new bind and never a wrong grant.
#[checklist_test_pg::pg_test]
async fn a_changed_generation_costs_one_bind_and_no_new_row() {
    let (case, project) = bound_case("codex", &Seen::first()).await;
    let first = bound(&ask_new(&case, &Seen::first()).await);
    enroll(&case.fixture, &case.machine, &case.key, &first).await;
    let changed = Seen::first()
        .recreated()
        .with("/marks/handle", json!("81:9103000000000000aabbccde"));
    let missing = Seen::first().recreated().with("/marks", Value::Null);
    for (seen, state) in [(&changed, "not_recognised"), (&missing, "not_recognised")] {
        refused(&ask_new(&case, seen).await, state, false);
        refused(&ask_again(&case, &first, seen).await, state, true);
    }
    let (status, reply) = bind_at(&case, &changed, &project).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    bound(&ask_new(&case, &changed).await);
    let again = bound(&ask_again(&case, &first, &changed).await);
    assert!(again == first);
    assert_eq!(
        rows(&case).await.len(),
        1,
        "the same row moved to the present folder"
    );
}
