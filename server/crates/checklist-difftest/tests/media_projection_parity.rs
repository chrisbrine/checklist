//! Owner starter adoption and close readiness in the media service.

#[path = "media_projection/bulk_selection.rs"]
mod bulk_selection;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

use checklist_api_registry::registry::{Access, deployment_routes};
use checklist_store_admission::{ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_media_authoring::{self as media, Fault, Method, Record};
use checklist_store_runtime::media_decisions::{MediaDecisions, Method as DecisionMethod};
use identity_fixture::{
    Fixture, OTHER_PROJECT, OWNER_ID, PROJECT, RECOVERY_TEST_KEY, sign_command,
};
use serde_json::{Value, json};

const BASIS: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const STAMP: &str = "2026-12-06T00:00:00Z";

#[test]
fn owner_media_projections_use_existing_generated_routes() {
    let routes = deployment_routes().unwrap();
    for (method, path) in [
        ("POST", "/v1/commands/media_type_adopt_starter"),
        ("GET", "/v1/queries/media_round_header"),
    ] {
        assert!(
            routes
                .iter()
                .any(|r| r.method == method && r.path == path && r.access == Access::Client)
        );
    }
}

#[tokio::test]
async fn owner_starter_and_round_readiness_keep_scope_and_exact_review_basis() {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
        .bind(PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let adopted = adopt(&fixture).await;
    let round = success(
        write(
            &fixture,
            Method::RoundCreate,
            json!({
                "type_id":adopted["id"], "title":"Fixture close readiness",
            }),
        )
        .await,
    );
    let round_id = round["id"].as_str().unwrap();
    record_manifest(&fixture, round_id).await;
    let token = &fixture.owner.access_token;
    let args = json!({"round_id":round_id});
    let result = fixture
        .service
        .read_media(token, Method::RoundHeader, PROJECT, &args)
        .await
        .unwrap();
    assert_eq!(
        result.data["closure_readiness"],
        json!({"pending":1,"stale":1,"missing_follow_up":1})
    );
    let blockers = result.data["closure_readiness_blockers"]
        .as_array()
        .unwrap();
    assert_eq!(blockers.len(), 3);
    assert_eq!(blockers[0]["decision_id"], "missing-decision");
    assert_eq!(blockers[0]["review_basis_signature"], BASIS);
    assert_close_refuses(&fixture, &result.data).await;
    assert_round_scope(&fixture, &args).await;
}

async fn assert_close_refuses(fixture: &Fixture, result: &Value) {
    let service = MediaDecisions::new(
        fixture.store.clone(),
        fixture.service.clone(),
        RECOVERY_TEST_KEY,
        1,
    );
    let args = json!({"round_id":result["id"],"expected_revision":result["revision"],
        "observed_context_token":result["observed_context_token"],
        "manifest_id":result["manifest"]["id"],"manifest_digest":result["manifest"]["digest"]});
    let method = DecisionMethod::RoundFinish;
    let signed = sign_command(fixture, method.name(), Some(PROJECT), &args).await;
    let result = service
        .write(
            &fixture.owner.access_token,
            method,
            PROJECT,
            &args,
            signed.mutation(),
        )
        .await
        .unwrap();
    assert!(
        matches!(result.outcome, ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) if code=="MEDIA_UNRESOLVED")
    );
}

async fn assert_round_scope(fixture: &Fixture, args: &Value) {
    let token = &fixture.owner.access_token;
    assert!(
        fixture
            .service
            .read_media(token, Method::RoundHeader, OTHER_PROJECT, args)
            .await
            .is_err()
    );
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    assert!(
        fixture
            .service
            .read_media(token, Method::RoundHeader, PROJECT, args)
            .await
            .is_err()
    );
}

async fn adopt(fixture: &Fixture) -> Value {
    let stale = write(
        fixture,
        Method::TypeAdoptStarter,
        json!({"starter":"generic","expected_revision":99}),
    )
    .await;
    assert!(
        matches!(stale, ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) if code=="REVISION_CONFLICT")
    );
    let token = &fixture.owner.access_token;
    let current = fixture
        .service
        .read_media(token, Method::Navigation, PROJECT, &json!({}))
        .await
        .unwrap();
    let foreign = fixture
        .service
        .read_media(token, Method::Navigation, OTHER_PROJECT, &json!({}))
        .await
        .unwrap();
    let swapped = write(
        fixture,
        Method::TypeAdoptStarter,
        json!({"starter":"generic","expected_revision":1,"if_match":foreign.etag}),
    )
    .await;
    assert!(
        matches!(swapped, ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) if code=="REVISION_CONFLICT")
    );
    let result = success(
        write(
            fixture,
            Method::TypeAdoptStarter,
            json!({"starter":"generic","expected_revision":1,"if_match":current.etag}),
        )
        .await,
    );
    assert_eq!(result["starter_id"], "generic");
    assert!(result["adopted_revision_id"].is_string());
    result
}

async fn write(fixture: &Fixture, method: Method, args: Value) -> ReceiptOutcome {
    let signed = sign_command(fixture, method.name(), Some(PROJECT), &args).await;
    fixture
        .service
        .write_media(
            &fixture.owner.access_token,
            method,
            PROJECT,
            &args,
            signed.mutation(),
        )
        .await
        .unwrap()
        .outcome
}

fn success(outcome: ReceiptOutcome) -> Value {
    match outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => value,
        other => panic!("expected an inline successful receipt, got {other:?}"),
    }
}

async fn record_manifest(fixture: &Fixture, round_id: &str) {
    let mut tx = fixture.pool.begin().await.unwrap();
    let mut round = media::get_record(&mut tx, PROJECT, media::ROUND, round_id)
        .await
        .unwrap();
    let (definition, context) = media::rounds::parts(&mut tx, &round).await.unwrap();
    let mut entries = Vec::new();
    for kind in ["missing", "pending", "stale", "covered", "linked"] {
        entries.push(
            member(&mut tx, &round, &definition, &context, kind)
                .await
                .unwrap(),
        );
    }
    let selected = entries
        .iter()
        .map(|(item, target)| (item, target))
        .collect::<Vec<_>>();
    let basis =
        checklist_store_media_decisions::build_manifest(&round, &definition, &context, &selected)
            .unwrap();
    let manifest = record(media::MANIFEST, "fixture-manifest", basis);
    media::insert_record(&mut tx, &manifest, None)
        .await
        .unwrap();
    round.body["manifest_id"] = json!(manifest.id());
    round.body["state"] = json!("open");
    media::replace_head(&mut tx, &mut round).await.unwrap();
    tx.commit().await.unwrap();
}

async fn member(
    db: &mut sqlx::PgConnection,
    round: &Record,
    definition: &Record,
    context: &Record,
    kind: &str,
) -> Result<(Record, Record), Fault> {
    let mut item = record(
        media::ITEM,
        kind,
        json!({"round_id":round.id(),"state":"published"}),
    );
    let target = record(
        media::TARGET,
        &format!("{kind}-target"),
        json!({
            "round_id":round.id(),"item_id":kind,"type_revision_id":definition.id(),
            "context_id":context.id(),"publication_ready":true,"review_basis_signature":BASIS,
        }),
    );
    if kind != "pending" {
        let mut decision = record(
            "media_owner_decision",
            &format!("{kind}-decision"),
            json!({
                "round_id":round.id(),"item_id":kind,"target_id":target.id(),
                "disposition":"changes_requested",
                "review_basis_signature":if kind == "stale" { "old" } else { BASIS },
                "no_follow_up_reason":if kind == "covered" { "Handled in a separate brief" } else { "\u{00a0}" },
            }),
        );
        if kind == "covered" {
            decision.body["fixture_payload"] = json!("x".repeat(150_000));
        }
        media::insert_record(db, &decision, None).await?;
        if kind == "linked" {
            let link = record(
                "media_rework_link",
                "linked-follow-up",
                json!({
                    "round_id":round.id(),"item_id":kind,"decision_id":decision.id(),
                    "state":"worker_reason","follow_up_reason":"A verified fixture reason",
                }),
            );
            media::insert_record(db, &link, None).await?;
        }
        item.body["last_decision_id"] = json!(decision.id());
    }
    media::insert_record(db, &item, None).await?;
    media::insert_record(db, &target, None).await?;
    Ok((item, target))
}

fn record(family: &'static str, id: &str, mut body: Value) -> Record {
    body["id"] = json!(id);
    body["project_id"] = json!(PROJECT);
    body["revision"] = json!(1);
    body["created_at"] = json!(STAMP);
    Record { family, body }
}
