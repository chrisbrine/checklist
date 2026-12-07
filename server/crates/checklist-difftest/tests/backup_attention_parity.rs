//! Owner storage status reports only proved maintenance facts and visible links.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

use checklist_store_admission::{ReceiptOutcome, Terminal};
use checklist_store_records::backup_records::attention::record_capture_failure;
use checklist_store_runtime::backup_records::BackupRecords;
use identity_fixture::{Fixture, OWNER_ID, PROJECT, sign_command};
use serde_json::{Value, json};
use uuid::Uuid;

const SOURCE: &str = "00000000-0000-4000-8000-000000000191";
const FOREIGN_SOURCE: &str = "00000000-0000-4000-8000-000000000192";
const BACKUP: &str = "00000000-0000-4000-8000-000000000193";

#[tokio::test]
async fn owner_backup_status_has_observed_schedule_and_rehearsal_only() {
    let fixture = Fixture::new().await;
    let status = BackupRecords::new(fixture.store.clone(), fixture.service.clone())
        .storage_status(&fixture.owner.access_token)
        .await
        .unwrap();
    assert_eq!(status["automatic_backup"]["status"], "unobserved");
    assert_eq!(
        status["automatic_backup"]["reason"],
        "capture_scheduler_unobserved"
    );
    assert!(status["automatic_backup"].get("next_run_at").is_none());
    assert!(status.get("last_verified_rehearsal").is_none());
}

#[tokio::test]
async fn owner_backup_failure_links_are_exact_and_currently_scoped() {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::raw_sql(include_str!("backup_attention_parity/fixtures.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    let service = BackupRecords::new(fixture.store.clone(), fixture.service.clone());
    let owner = &fixture.owner.access_token;
    record(&fixture, FOREIGN_SOURCE).await;
    assert_no_links(&service.storage_status(owner).await.unwrap()["latest"]);

    record(&fixture, SOURCE).await;
    let status = service.storage_status(owner).await.unwrap();
    assert_eq!(status["latest"]["backup_id"], BACKUP);
    assert_eq!(status["latest"]["project_id"], PROJECT);
    assert_eq!(status["latest"]["task_id"], "affected-ticket");
    assert_eq!(status["latest"]["request_id"], "affected-request");
    assert_eq!(status["latest"]["note_id"], "affected-note");
    assert!(!status.to_string().contains("fixture-first"));

    stale_note_is_not_a_link(&fixture, &service).await;
    revoked_grant_and_foreign_incarnation_are_hidden(&fixture, &service).await;
    dismiss_current_only(&fixture, &service).await;
}

async fn record(fixture: &Fixture, source: &str) {
    let mut db = fixture.pool.begin().await.unwrap();
    let work = record_capture_failure(
        &mut db,
        BACKUP.parse().unwrap(),
        "NOT_FOUND",
        Some(source.parse::<Uuid>().unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(work.events.len(), 1);
    assert_eq!(work.events[0].kind, "backup_attention_changed");
    assert_eq!(work.events[0].visibility, "owner");
    assert_eq!(work.events[0].payload, json!({}));
    assert!(work.events[0].project_id.is_none() && work.events[0].entity_id.is_none());
    db.commit().await.unwrap();
}

async fn stale_note_is_not_a_link(fixture: &Fixture, service: &BackupRecords) {
    sqlx::query(
        "UPDATE checklist.messages SET details=details || '{\"form_revision\":2}'
         WHERE project_id=$1 AND id='affected-note'",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let status = service
        .storage_status(&fixture.owner.access_token)
        .await
        .unwrap();
    assert_eq!(status["latest"]["request_id"], "affected-request");
    assert!(status["latest"].get("note_id").is_none());
}

async fn revoked_grant_and_foreign_incarnation_are_hidden(
    fixture: &Fixture,
    service: &BackupRecords,
) {
    let token = &fixture.owner.access_token;
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    assert_no_links(&service.storage_status(token).await.unwrap()["latest"]);
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=NULL,generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    sqlx::query("UPDATE checklist.backup_generations SET details=details || jsonb_build_object('failure_incarnation',$2::uuid) WHERE id=$1")
        .bind(BACKUP).bind(Uuid::new_v4()).execute(&fixture.pool).await.unwrap();
    assert_no_links(&service.storage_status(token).await.unwrap()["latest"]);
    record(fixture, SOURCE).await;
}

async fn dismiss_current_only(fixture: &Fixture, service: &BackupRecords) {
    let token = &fixture.owner.access_token;
    for (id, expected) in [(FOREIGN_SOURCE, false), (BACKUP, true)] {
        let args = json!({"failure_id":id});
        let signed = sign_command(fixture, "backup_attention_dismiss", None, &args).await;
        let receipt = service
            .dismiss_attention(token, &args, signed.mutation())
            .await
            .unwrap();
        assert_eq!(
            matches!(
                receipt.outcome,
                ReceiptOutcome::Terminal(Terminal::Success(_))
            ),
            expected,
        );
    }
    let status = service.storage_status(token).await.unwrap();
    assert_no_links(&status["latest"]);
    assert_eq!(status["latest"]["backup_id"], BACKUP);
    assert_eq!(status["latest"]["failure_code"], "NOT_FOUND");
    assert!(status["latest"]["attention_dismissed_at"].is_string());
}

fn assert_no_links(latest: &Value) {
    for field in ["project_id", "task_id", "request_id", "note_id"] {
        assert!(latest.get(field).is_none(), "unexpected {field}");
    }
}
