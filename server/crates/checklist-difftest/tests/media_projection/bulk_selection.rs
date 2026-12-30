use super::{BASIS, DecisionMethod, Fixture, Method, OTHER_PROJECT, PROJECT, RECOVERY_TEST_KEY};
use super::{media, record, sign_command, success, write};
use crate::identity_fixture::{Key, machine_approval, native_binding};
use axum::{Json, http::Extensions, response::IntoResponse};
use checklist_api_registry::registry::{Access, Config, Registry, deployment_routes};
use checklist_domain::{
    identity::{Origin, Permission, encode_secret},
    media_authoring::canonical_query_filter,
};
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};
use std::sync::{Arc, LazyLock};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
    task::JoinHandle,
};

const ROUTE: &str = "/v1/queries/media_bulk_selection";

#[checklist_test_pg::pg_test]
fn bulk_selection_is_registered_as_client_get() {
    let routes = deployment_routes().unwrap();
    assert!(
        routes
            .iter()
            .any(|r| r.method == "GET" && r.path == ROUTE && r.access == Access::Client)
    );
}

#[tokio::test]
async fn assembled_bulk_selection_uses_exact_scoped_snapshot() {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
        .bind(PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let round = seed_round(&fixture).await;
    let (endpoint, task) = serve(&fixture).await;
    let requester = Requester {
        client: Client::builder().no_proxy().build().unwrap(),
        endpoint,
        round,
        token: fixture.owner.access_token.clone(),
    };
    let filter =
        json!({"list":{"group_by":["direction"]},"filter":{"metadata":{"character":"One"}}});
    let (status, result) = requester.get(PROJECT, &filter).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let data = &result["data"];
    assert_eq!(data["selected_count"], 2);
    assert_eq!(data["unpublished"], 1);
    assert_eq!(
        data["entries"][0],
        json!({"item_id":"bulk-z","expected_revision":1,"target_id":"bulk-z-target",
        "review_basis_signature":BASIS,"candidate_ids":["bulk-z-take"],"disposition":"pending",
        "title":"bulk-z","agent_suggestions":["needs_look"]})
    );
    assert_eq!(data["entries"][1]["item_id"], "bulk-a");
    assert!(data["entries"][1].get("agent_suggestions").is_none());
    assert_eq!(data["round_id"], requester.round);
    assert_eq!(data["state"], "open");
    assert_eq!(data["manifest_id"], "bulk-manifest");
    assert_eq!(data["manifest_digest"].as_str().unwrap().len(), 64);
    assert!(data["observed_context_token"].is_string());
    assert_refusals(&requester, &filter).await;
    assert_worker_refused(&fixture, &requester, &filter).await;
    assert_stale(&fixture, data).await;
    task.abort();
}

struct Requester {
    client: Client,
    endpoint: Url,
    round: String,
    token: String,
}

impl Requester {
    async fn get(&self, project: &str, body: &Value) -> (StatusCode, Value) {
        self.get_as(project, body, &self.token).await
    }

    async fn get_as(&self, project: &str, body: &Value, token: &str) -> (StatusCode, Value) {
        let wire = encode_secret(&canonical_query_filter(body).unwrap());
        let mut url = self.endpoint.clone();
        url.query_pairs_mut()
            .append_pair("project_id", project)
            .append_pair("round_id", &self.round)
            .append_pair("filter", &wire);
        let response = self
            .client
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        (
            response.status(),
            serde_json::from_slice(&response.bytes().await.unwrap()).unwrap(),
        )
    }
}

async fn assert_refusals(requester: &Requester, filter: &Value) {
    let explicit = json!({"list":{},"item_ids":["bulk-a"]});
    let (status, result) = requester.get(PROJECT, &explicit).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["data"]["selected_count"], 1);
    assert_eq!(result["data"]["entries"][0]["item_id"], "bulk-a");
    assert_eq!(result["data"]["entries"][0]["candidate_ids"], json!([]));
    assert_eq!(
        requester.get(OTHER_PROJECT, filter).await.0,
        StatusCode::NOT_FOUND
    );
    let invalid = json!({"list":{},"item_ids":["bulk-a"],"filter":{}});
    assert_eq!(
        requester.get(PROJECT, &invalid).await.0,
        StatusCode::BAD_REQUEST
    );
    let missing = json!({"list":{},"item_ids":["bulk-a","absent"]});
    assert_eq!(
        requester.get(PROJECT, &missing).await.0,
        StatusCode::NOT_FOUND
    );
}

async fn assert_worker_refused(fixture: &Fixture, requester: &Requester, filter: &Value) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Read);
    let mut binding = native_binding();
    binding.capabilities = [Method::BulkSelection.name().to_owned()].into();
    approval.workspaces[0].capabilities = binding.capabilities.clone();
    let machine = fixture
        .enroll_approved_machine("bulk-selection-worker", &key, approval)
        .await;
    let agent = fixture.agent(&key, &machine, &binding).await;
    let (status, body) = requester.get_as(PROJECT, filter, &agent.access_token).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

async fn serve(fixture: &Fixture) -> (Url, JoinHandle<()>) {
    static BUDGET: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(8_000_000)));
    let (_, wakes) = watch::channel(());
    let registry = Registry::new(
        Config {
            pool: fixture.pool.clone(),
            store: fixture.store.clone(),
            identity: fixture.service.clone(),
            verifier: *RECOVERY_TEST_KEY,
            cursor_key: [59; 32],
            key_version: 1,
            origin: Origin::parse("https://identity.example").unwrap(),
            transfer_origin: None,
            objects: None,
        },
        wakes,
        |_, value| Json(value.clone()).into_response(),
        |_: &Extensions, value| value.to_owned().into_response(),
        |_, bytes| {
            BUDGET
                .clone()
                .try_acquire_many_owned(bytes.try_into().ok()?)
                .ok()
        },
    );
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let endpoint =
        Url::parse(&format!("http://{}{ROUTE}", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, registry.routers().ordinary)
            .await
            .unwrap()
    });
    (endpoint, task)
}

async fn seed_round(fixture: &Fixture) -> String {
    let navigation = fixture
        .service
        .read_media(
            &fixture.owner.access_token,
            Method::Navigation,
            PROJECT,
            &json!({}),
        )
        .await
        .unwrap();
    let adopted = success(
        write(
            fixture,
            Method::TypeAdoptStarter,
            json!({"starter":"animation","expected_revision":1,"if_match":navigation.etag}),
        )
        .await,
    );
    let round = success(
        write(
            fixture,
            Method::RoundCreate,
            json!({"type_id":adopted["id"],"title":"Selection fixture"}),
        )
        .await,
    );
    let round_id = round["id"].as_str().unwrap();
    let mut tx = fixture.pool.begin().await.unwrap();
    let mut round = media::get_record(&mut tx, PROJECT, media::ROUND, round_id)
        .await
        .unwrap();
    let (definition, context) = media::rounds::parts(&mut tx, &round).await.unwrap();
    let members = seed_members(&mut tx, round_id, definition.id(), context.id()).await;
    let selected = members.iter().map(|(i, t)| (i, t)).collect::<Vec<_>>();
    let basis =
        checklist_store_media_decisions::build_manifest(&round, &definition, &context, &selected)
            .unwrap();
    let manifest = record(media::MANIFEST, "bulk-manifest", basis);
    media::insert_record(&mut tx, &manifest, None)
        .await
        .unwrap();
    let suggestion = record(
        media::SUGGESTION,
        "bulk-suggestion",
        json!({"round_id":round_id,
        "item_id":"bulk-z","target_id":"bulk-z-target","review_basis_signature":BASIS,
        "disposition":"needs_look"}),
    );
    media::insert_record(&mut tx, &suggestion, None)
        .await
        .unwrap();
    round.body["manifest_id"] = json!(manifest.id());
    round.body["state"] = json!("open");
    media::replace_head(&mut tx, &mut round).await.unwrap();
    tx.commit().await.unwrap();
    round_id.to_owned()
}

async fn seed_members(
    db: &mut sqlx::PgConnection,
    round_id: &str,
    definition: &str,
    context: &str,
) -> Vec<(media::Record, media::Record)> {
    let templates = [
        ("bulk-a", "E", "One"),
        ("bulk-z", "N", "One"),
        ("bulk-hidden", "NE", "Other"),
        ("bulk-draft", "W", "One"),
    ];
    let mut members = Vec::new();
    for (id, direction, character) in templates {
        let mut target = record(
            media::TARGET,
            &format!("{id}-target"),
            json!({
            "round_id":round_id,"item_id":id,"type_revision_id":definition,"context_id":context,
            "title":id,"metadata":{"character":character,"direction":direction},"publication_ready":true,
            "review_basis_signature":BASIS }),
        );
        if id != "bulk-a" {
            target.body["candidate_ids"] = json!([format!("{id}-take")]);
        }
        let item = record(
            media::ITEM,
            id,
            json!({"round_id":round_id,"draft_target_id":target.id()}),
        );
        media::insert_record(db, &item, None).await.unwrap();
        media::insert_record(db, &target, None).await.unwrap();
        if id != "bulk-draft" {
            members.push((item, target));
        }
    }
    members
}

async fn assert_stale(fixture: &Fixture, old: &Value) {
    let round_id = old["round_id"].as_str().unwrap();
    let mut tx = fixture.pool.begin().await.unwrap();
    let mut round = media::get_record(&mut tx, PROJECT, media::ROUND, round_id)
        .await
        .unwrap();
    let old_manifest = media::get_record(&mut tx, PROJECT, media::MANIFEST, "bulk-manifest")
        .await
        .unwrap();
    let new_manifest = record(media::MANIFEST, "bulk-replacement", old_manifest.body);
    media::insert_record(&mut tx, &new_manifest, None)
        .await
        .unwrap();
    round.body["manifest_id"] = json!(new_manifest.id());
    media::replace_head(&mut tx, &mut round).await.unwrap();
    tx.commit().await.unwrap();

    let item = &old["entries"][0];
    let args = json!({"round_id":round_id,"expected_revision":old["expected_revision"],
        "observed_context_token":old["observed_context_token"],"manifest_id":old["manifest_id"],
        "manifest_digest":old["manifest_digest"],"disposition":"needs_look","items":[{
            "item_id":item["item_id"],"expected_revision":item["expected_revision"],
            "target_id":item["target_id"],"review_basis_signature":item["review_basis_signature"]}]});
    let method = DecisionMethod::BulkPrepare;
    let signed = sign_command(fixture, method.name(), Some(PROJECT), &args).await;
    let service = super::MediaDecisions::new(
        fixture.store.clone(),
        fixture.service.clone(),
        RECOVERY_TEST_KEY,
        1,
    );
    let outcome = service
        .write(
            &fixture.owner.access_token,
            method,
            PROJECT,
            &args,
            signed.mutation(),
        )
        .await
        .unwrap()
        .outcome;
    assert!(
        matches!(outcome, super::ReceiptOutcome::Terminal(super::Terminal::Failure { ref code, .. })
        if code == "MEDIA_CONTEXT_CHANGED"),
        "{outcome:?}"
    );
}
