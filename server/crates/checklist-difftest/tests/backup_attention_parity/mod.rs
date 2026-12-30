//! Owner storage status reports only proved maintenance facts and visible links.

pub(crate) use checklist_difftest_support::identity as identity_fixture;

use checklist_store_admission::{ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_backup_records::attention::record_capture_failure;
use checklist_store_runtime::backup_records::BackupRecords;
use identity_fixture::{Fixture, OWNER_ID, OWNER_PRINCIPAL, PROJECT, sign_command};
use serde_json::{Value, json};
use uuid::Uuid;

const SOURCE: &str = "00000000-0000-4000-8000-000000000191";
const FOREIGN_SOURCE: &str = "00000000-0000-4000-8000-000000000192";
const BACKUP: &str = "00000000-0000-4000-8000-000000000193";

const LOSS_CONTRACT: &str =
    include_str!("../../../../../contracts/storage-managed-file-loss.schema.json");
const CAPACITY_CONTRACT: &str =
    include_str!("../../../../../contracts/backup-capacity-attention.schema.json");

fn assert_contract(schema: &Value, report: &Value) {
    jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(schema)
        .unwrap()
        .validate(report)
        .unwrap();
}

async fn seed_failed_operation(fixture: &Fixture, backup: Uuid) -> Uuid {
    let command = Uuid::new_v4();
    let error = Uuid::new_v4();
    sqlx::query(include_str!("failed_operation.sql"))
        .bind(backup)
        .bind(command.to_string())
        .bind(error.to_string())
        .bind(OWNER_PRINCIPAL)
        .execute(&fixture.pool)
        .await
        .unwrap();
    command
}

#[checklist_test_pg::pg_test]
async fn capacity_and_deadline_have_distinct_owner_attention_reasons() {
    let fixture = Fixture::new().await;
    let backup = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at)
         VALUES($1,1,'incomplete',clock_timestamp())",
    )
    .bind(backup.to_string())
    .execute(&fixture.pool)
    .await
    .unwrap();
    let command = seed_failed_operation(&fixture, backup).await;
    let schema: Value = serde_json::from_str(CAPACITY_CONTRACT).unwrap();
    let service = BackupRecords::new(fixture.store.clone(), fixture.service.clone());
    for (code, reason) in [
        ("BACKUP_CAPACITY_EXCEEDED", "snapshot_object_capacity"),
        ("BACKUP_DEADLINE_EXCEEDED", "snapshot_deadline"),
    ] {
        let mut db = fixture.pool.begin().await.unwrap();
        record_capture_failure(&mut db, backup, code, None)
            .await
            .unwrap();
        db.commit().await.unwrap();
        let status = service
            .storage_status(&fixture.owner.access_token)
            .await
            .unwrap();
        let attention = &status["backup_capacity_attention"];
        assert_eq!(attention["command_id"], json!(command));
        assert_eq!(attention["error_code"], code);
        assert_eq!(attention["reason"], reason);
        assert_contract(&schema, attention);
    }
}

#[checklist_test_pg::pg_test]
async fn retirement_preview_keeps_unrecorded_staging_ids_outside_the_digest() {
    use checklist_store_backup_records::{Selection, prune_preview, scratch::preview_retirement};
    let fixture = Fixture::new().await;
    let indexed = Uuid::new_v4();
    let orphan = Uuid::new_v4();
    seed_failed_operation(&fixture, indexed).await;
    let mut db = fixture.pool.begin().await.unwrap();
    let digest = prune_preview(&mut db, Selection::IncompleteOnly)
        .await
        .unwrap()["preview_sha256"]
        .clone();
    let work = preview_retirement(
        &mut db,
        Selection::IncompleteOnly,
        Some(vec![indexed, orphan]),
    )
    .await
    .unwrap();
    let Terminal::Success(ReceiptBody::Inline(report)) = work.outcome else {
        panic!("expected the incomplete preview report");
    };
    assert_eq!(report["preview_sha256"], digest);
    assert_eq!(
        report["orphan_staging_directories"],
        json!([
            {"operation_id":orphan,"action":"kept","reason":"unrecorded"}
        ])
    );
    let contract: Value = serde_json::from_str(include_str!("../../../../../contracts/backup-incomplete-retirement.schema.json"))
    .unwrap();
    assert_contract(&contract["properties"]["preview_result"], &report);
    assert_eq!(report["has_more_orphan_staging"], false);
}

#[checklist_test_pg::pg_test]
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

async fn seed_attention_fixture() -> (Fixture, Uuid, BackupRecords) {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::raw_sql(include_str!("fixtures.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    let command = seed_failed_operation(&fixture, BACKUP.parse().unwrap()).await;
    let service = BackupRecords::new(fixture.store.clone(), fixture.service.clone());
    (fixture, command, service)
}

#[checklist_test_pg::pg_test]
async fn owner_backup_failure_links_are_exact_and_currently_scoped() {
    let (fixture, command, service) = seed_attention_fixture().await;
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
    assert!(!status["latest"].to_string().contains("fixture-first"));
    let attention = &status["backup_missing_attachment_attention"];
    let schema: Value = serde_json::from_str(LOSS_CONTRACT).unwrap();
    assert_contract(
        &json!({"$defs":schema["$defs"],"$ref":"#/$defs/attention"}),
        attention,
    );
    assert_eq!(attention["command_id"], json!(command));
    assert_eq!(attention["failure_id"], BACKUP);
    assert_eq!(attention["record_id"], SOURCE);
    assert_eq!(attention["relative_path"], "fixture-first");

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
    assert!(status["backup_missing_attachment_attention"].is_null());
}

fn assert_no_links(latest: &Value) {
    for field in ["project_id", "task_id", "request_id", "note_id"] {
        assert!(latest.get(field).is_none(), "unexpected {field}");
    }
}

#[checklist_test_pg::pg_test]
async fn browser_reader_storage_status_reads_missing_attachment_attention() {
    use checklist_difftest_support::browser::reader::{LOGIN, ORIGIN, enroll};
    use checklist_store_core::{VerifiedBrowserOwner, with_verified_browser_owner};

    let (fixture, command, service) = seed_attention_fixture().await;
    record(&fixture, SOURCE).await;
    let reader = enroll(&fixture).await;
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM checklist.project_grants WHERE issuer_id=$1"
        )
        .bind(&reader.credentials.issuer_id)
        .fetch_one(&fixture.pool)
        .await
        .unwrap(),
        0
    );
    let verified = VerifiedBrowserOwner {
        login: LOGIN.into(),
        origin: ORIGIN.into(),
        session: reader.session.clone(),
    };
    let status = with_verified_browser_owner(
        verified,
        service.storage_status(&reader.credentials.access_token),
    )
    .await
    .unwrap();
    assert_eq!(status["latest"]["project_id"], PROJECT);
    assert_eq!(status["latest"]["task_id"], "affected-ticket");
    assert_eq!(status["latest"]["request_id"], "affected-request");
    assert_eq!(status["latest"]["note_id"], "affected-note");
    assert_eq!(status["backup_missing_attachment_attention"]["command_id"], json!(command));
    assert_eq!(status["backup_missing_attachment_attention"]["record_id"], SOURCE);
    assert_browser_storage_status_fences(&fixture, &service, &reader.credentials.issuer_id).await;
}

async fn assert_browser_storage_status_fences(
    fixture: &Fixture,
    service: &BackupRecords,
    reader_id: &str,
) {
    use checklist_domain::identity::Permission;
    use checklist_store_backup_records::attention;

    let (_, machine) = fixture.machine(Permission::Read).await;
    assert!(service.storage_status(&machine.access_token).await.is_err());
    let mut tx = fixture.pool.begin().await.unwrap();
    let machine_status = attention::status(&mut tx, &machine.issuer_id).await.unwrap();
    assert_no_links(&machine_status["latest"]);
    assert!(machine_status["backup_missing_attachment_attention"].is_null());

    sqlx::query("UPDATE checklist.issuer_bindings SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(reader_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    let revoked_status = attention::status(&mut tx, reader_id).await.unwrap();
    assert_no_links(&revoked_status["latest"]);
    assert!(revoked_status["backup_missing_attachment_attention"].is_null());
    tx.rollback().await.unwrap();
}
