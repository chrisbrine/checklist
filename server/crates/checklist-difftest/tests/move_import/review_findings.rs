use super::fixture::{Key, Services, Synthetic, Target, file_digest};
use checklist_domain::identity::Audience;
use checklist_store_activity::{CursorKey, HistoryQuery, HistorySubject};
use checklist_store_activity_service::activity::ActivityRequest;
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::Identity;
use checklist_store_records::importer::{Error, ImportStorage, digest, hex};
use checklist_store_runtime::Store;
use checklist_store_runtime::activity::{AuthorizeActivity, Coverage};
use checklist_store_runtime::identity::Subject;
use serde_json::{Value, json};
use std::fs;

// The shared enrollment fixture supplies genuine owner and agent subjects for this read-path test.
use crate::identity_fixture;

const PROJECT: &str = "fictional-project";
const BUDGET: i64 = 1024 * 1024 * 1024;

#[tokio::test]
async fn importer_refuses_a_second_actor_at_the_admission_lock() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "replay-cutover");
    let target = services.target().await;
    let held = checklist_store_core::begin_exclusive(&target.pool)
        .await
        .unwrap();
    let importer = target.open(&source);
    assert_eq!(
        importer.project().await,
        Err(Error::Database(Some("55P03".into())))
    );
    held.rollback().await.unwrap();
    importer.project().await.unwrap();
}

#[tokio::test]
async fn importer_pins_text_settings_on_the_connection_that_writes() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "replay-cutover");
    let target = services.target().await;
    sqlx::raw_sql(
        "CREATE FUNCTION checklist.fixture_move_format() RETURNS trigger LANGUAGE plpgsql AS $$
          BEGIN
            IF current_setting('bytea_output') <> 'hex' OR current_setting('datestyle') <> 'ISO, MDY'
                OR current_setting('intervalstyle') <> 'postgres' OR current_setting('extra_float_digits') <> '1'
                OR current_setting('timezone') <> 'UTC' OR current_setting('quote_all_identifiers') <> 'off'
                OR replace(current_setting('search_path'), ' ', '') <> 'pg_catalog,pg_temp' THEN
              RAISE EXCEPTION 'move session formatting drift';
            END IF;
            RETURN NEW;
          END $$;
         CREATE TRIGGER fixture_move_format BEFORE INSERT ON checklist.move_import
         FOR EACH ROW EXECUTE FUNCTION checklist.fixture_move_format()",
    )
    .execute(&target.pool)
    .await
    .unwrap();
    let inherited = target.pool.connect_options().as_ref().clone().options([
        ("bytea_output", "escape"),
        ("datestyle", "German,DMY"),
        ("intervalstyle", "sql_standard"),
        ("extra_float_digits", "-3"),
        ("timezone", "America/Vancouver"),
        ("quote_all_identifiers", "on"),
        ("search_path", "public"),
    ]);
    target.pool.set_connect_options(inherited);
    target.open(&source).project().await.unwrap();
}

#[tokio::test]
async fn real_export_projects_hexadecimal_descriptor_page_ids() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable-graph");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();
    assert!(target.scalar::<bool>(
        "SELECT count(*)=2 AND bool_and(page_id LIKE '%0000000000000080') FILTER (WHERE first_item=128)
         FROM checklist.storage_job_descriptor_pages",
    ).await);
    assert_eq!(
        target
            .scalar::<i64>(
                "SELECT count(*) FROM checklist.storage_job_items WHERE section='initial_files'",
            )
            .await,
        129
    );
    source.verify_source_unchanged();
}

#[tokio::test]
async fn real_export_graph_deletion_replays_the_exact_first_reply() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable-graph-single");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();
    // Advance the separate active cleanup item before loading the saved command result.
    sqlx::query(
        "UPDATE checklist.storage_job_items SET state='retained',reason='already_missing'
                 WHERE section='files'",
    )
    .execute(&target.pool)
    .await
    .unwrap();
    let result = target
        .scalar::<Value>("SELECT result FROM checklist.commands WHERE method='media_round_delete'")
        .await;
    let mut db = target.pool.acquire().await.unwrap();
    let reply = checklist_store_media_decisions::project_deletion_result(&mut db, PROJECT, result)
        .await
        .unwrap();
    assert_eq!(
        reply,
        json!({
            "project_id": PROJECT,
            "round_id": "fictional-deleted-round",
            "deleted": true,
            "reason": "Synthetic deletion",
            "byte_deletion_receipt_id": "fictional-delete-receipt",
            "cleanup_state": "pending",
            "kept_attachments": [{"attachment_id":"fictional-attachment","task_id":"fictional-ticket"}],
            "files": [{"representation":"original","relative_path":"objects/old-0.bin","status":"held",
                       "reason":"reader_lease","reasons":["reader_lease","backup_required"]}]
        })
    );
    source.verify_source_unchanged();
}

#[tokio::test]
async fn real_export_replays_all_kept_attachment_pages_in_order() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable-kept-pages");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();

    let result = target
        .scalar::<Value>("SELECT result FROM checklist.commands WHERE method='media_round_delete'")
        .await;
    let mut db = target.pool.acquire().await.unwrap();
    let reply = checklist_store_media_decisions::project_deletion_result(&mut db, PROJECT, result)
        .await
        .unwrap();
    let expected: Vec<_> = (0..65)
        .rev()
        .map(|n| {
            json!({
                "attachment_id": format!("fictional-kept-{n:02}"),
                "task_id": "fictional-ticket", "task_key": "FIC-1",
                "status": "kept", "reason": "kept_with_ticket"
            })
        })
        .collect();
    assert_eq!(reply["kept_attachments"], json!(expected));
    assert_eq!(
        target
            .scalar::<i64>(
                "SELECT count(*) FROM checklist.attachments WHERE id LIKE 'fictional-kept-%'"
            )
            .await,
        65
    );
    source.verify_source_unchanged();
}

#[tokio::test]
async fn real_export_project_history_keeps_worker_visibility() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();

    let [owner, agent] = history_subjects().await;
    assert_eq!(
        history_kinds(&target, owner).await,
        ["future_event_variant", "task_created"]
    );
    assert_eq!(history_kinds(&target, agent).await, ["task_created"]);
    source.verify_source_unchanged();
}

#[tokio::test]
async fn real_export_scoped_null_entity_backup_is_in_both_histories() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable-backup-event");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();

    for subject in history_subjects().await {
        let reply = history(&target, subject, HistorySubject::Backup).await;
        let events = reply["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event["id"], "fictional-scoped-backup");
        assert_eq!(event["kind"], "backup_created");
        assert_eq!(
            event["data"],
            json!({
                "origin": "agent", "session_id": "fictional-worker", "reason": "Synthetic backup",
                "command_id": "00000000-0000-4000-8000-0000000000c1",
                "operation_id": "00000000-0000-4000-8000-0000000000c2",
                "manifest_sha256": hex(&digest(b"scoped backup manifest")),
                "captured_at": "2026-12-01T20:00:00Z", "verified_at": "2026-12-01T20:00:00Z"
            })
        );
    }
    source.verify_source_unchanged();
}

#[tokio::test]
async fn real_export_null_entity_activity_keeps_only_known_project_kinds_project_visible() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable-project-activity");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();

    let events = target
        .scalar::<Value>(
            "SELECT jsonb_agg(jsonb_build_array(kind,project_id,visibility) ORDER BY seq)
         FROM checklist.events WHERE entity_id IS NULL",
        )
        .await;
    assert_eq!(
        events,
        json!([
            ["task_bulk_edit", PROJECT, "project"],
            ["task_bulk_undo", PROJECT, "project"],
            ["release_set_completed", PROJECT, "project"],
            ["future_event_variant", PROJECT, "owner"],
            ["restore_copy_created", null, "owner"]
        ])
    );
    source.verify_source_unchanged();
}

async fn history_subjects() -> [Subject; 2] {
    let auth = identity_fixture::Fixture::new().await;
    let owner = auth
        .service
        .authenticate(&auth.owner.access_token, Audience::Owner)
        .await
        .unwrap();
    let (machine_key, machine) = auth
        .machine(checklist_domain::identity::Permission::Read)
        .await;
    let binding = identity_fixture::native_binding();
    let agent = auth.agent(&machine_key, &machine, &binding).await;
    let agent = auth
        .service
        .authenticate(&agent.access_token, Audience::Agent)
        .await
        .unwrap();
    [owner, agent]
}

struct ScopedHistory(Subject);

impl AuthorizeActivity for ScopedHistory {
    async fn authorize(
        &self,
        _: &mut sqlx::PgConnection,
        _: ActivityRequest<'_>,
    ) -> Result<Coverage, checklist_store_core::Error> {
        Coverage::new(self.0.clone(), vec![(PROJECT.into(), 1)], None)
    }
}

async fn history_kinds(target: &Target, subject: Subject) -> Vec<String> {
    history(target, subject, HistorySubject::Task("fictional-ticket")).await["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap().to_owned())
        .collect()
}

async fn history(target: &Target, caller: Subject, subject: HistorySubject<'_>) -> Value {
    let store = Store::for_verified_primary(
        target.pool.clone(),
        Identity {
            server_id: target.destination.server,
            incarnation: target.destination.incarnation,
        },
        AdmissionKey::new(&[53; 32]),
    );
    let mut output = Vec::new();
    store
        .activity_history(
            &ScopedHistory(caller),
            &CursorKey::new(1, [2; 32]),
            HistoryQuery {
                project: PROJECT,
                subject,
                after: None,
                limit: None,
            },
            &mut output,
        )
        .await
        .unwrap();
    serde_json::from_slice(&output).unwrap()
}

#[tokio::test]
async fn real_export_preserves_settings_only_backup_pin_without_consent() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable-backup-pins");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();

    let history = target
        .scalar::<Value>(
            "SELECT details FROM checklist.workflow_records
         WHERE family='legacy_backup_retention' AND state='historical'",
        )
        .await;
    assert_eq!(
        history["pins"],
        json!([
            {"manifest_sha256": hex(&digest(b"settings-only backup pin"))}
        ])
    );
    assert!(
        target
            .scalar::<bool>(
                "SELECT state='historical' AND NOT pinned FROM checklist.backup_generations",
            )
            .await
    );
    assert!(target.scalar::<bool>(
        "SELECT backup_keep_count=2 AND NOT EXISTS (SELECT FROM checklist.backup_retention_confirmations)
         FROM checklist.installation",
    ).await);
    source.verify_source_unchanged();
}

#[tokio::test]
async fn real_export_preserves_current_and_historical_upgrade_backup_protection() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable-backup-protection");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();

    let protection = target
        .scalar::<Option<Value>>(
            "SELECT (SELECT details->'upgrade_protection' FROM checklist.workflow_records
                 WHERE family='legacy_backup_retention' AND state='historical')",
        )
        .await;
    let expected = |id, manifest: &[u8]| {
        json!({
            "operation_id": id, "manifest_sha256": hex(&digest(manifest)), "protected": true,
            "source_fingerprint": hex(&digest(b"synthetic source")),
            "target_migration_checksum": hex(&digest(b"synthetic schema"))
        })
    };
    assert_eq!(
        protection,
        Some(json!({
            "current": expected("00000000-0000-4000-8000-0000000000c4", b"current upgrade backup"),
            "historical": [expected("00000000-0000-4000-8000-0000000000c5", b"previous upgrade backup")]
        }))
    );
    source.verify_source_unchanged();
}

#[tokio::test]
async fn real_export_materializes_metadata_and_finished_triage_lineage() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable-history");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();
    assert!(
        target
            .scalar::<bool>(
                "SELECT revision=12 AND confirmation_seq=1 AND last_revocation_seq=3
         AND grant_id='00000000-0000-4000-8000-0000000000af' AND current_designation_id IS NULL
         FROM checklist.orchestrator_head"
            )
            .await
    );
    assert!(target.scalar::<bool>("SELECT count(*)=2 AND bool_and(state='historical' AND
         CASE WHEN family='legacy_application_restore' THEN details->>'dispatch'='quarantined'
         ELSE details->>'newest_count'='8' AND details->>'daily_days'='13' END)
         FROM checklist.workflow_records WHERE family IN ('legacy_application_restore','legacy_backup_retention')").await);
    assert_eq!(
        target
            .scalar::<i32>("SELECT backup_keep_count FROM checklist.installation")
            .await,
        2
    );
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.backup_retention_confirmations")
            .await,
        0
    );
    assert!(target.scalar::<bool>("SELECT count(*)=2 AND bool_and(
         CASE WHEN id='prior-orchestration' THEN state='taken_over' AND revision=2 AND prior_id IS NULL
           AND ended_at='2026-12-01T20:01:00Z' ELSE id='next-orchestration' AND state='finished'
           AND prior_id='prior-orchestration' AND ended_at='2026-12-01T20:02:00Z' END)
         FROM checklist.triage_orchestrations").await);
    source.verify_source_unchanged();
}

#[tokio::test]
async fn promotion_refuses_another_capture_marker_and_same_named_bucket_on_another_endpoint() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable");
    let target = services.target().await;
    let importer = target.open(&source);
    importer.project().await.unwrap();
    let owner = Key::new();
    let verifier = Key::new();
    target.seed_owner(&owner).await;
    let bogus = refused_foreign_fence(&source, &target);
    let (_, binding) = importer.begin_verification([0x43; 32]).await.unwrap();
    let mut verification = target.verification(&source, importer.snapshot(), binding);
    verification.source_fence_digest = file_digest(&bogus);
    let signed = verifier.signed("independent-verification", verification);
    let approval = owner.signed("owner-cutover-approval", target.approval(&signed));
    assert!(matches!(
        importer
            .promote(verifier.public(), &bogus, None, &signed, &approval)
            .await,
        Err(Error::Unproved(_))
    ));

    check_reencoded_fence(&source, &target).await;

    let signed = verifier.signed(
        "independent-verification",
        target.verification(&source, importer.snapshot(), binding),
    );
    let approval = owner.signed("owner-cutover-approval", target.approval(&signed));
    let storage = same_bucket_at_other_endpoint();
    let different = target
        .open_with_inputs(&source, source.manifest, &source.fence, BUDGET, storage)
        .unwrap();
    assert!(matches!(
        source
            .promote(&different, &verifier, &signed, &approval)
            .await,
        Err(Error::Conflict(_))
    ));
    assert_eq!(target.mode().await, "read_only");
    source
        .promote(&importer, &verifier, &signed, &approval)
        .await
        .unwrap();
    assert_eq!(target.mode().await, "writable");
    source.verify_source_unchanged();
}

fn refused_foreign_fence(source: &Synthetic, target: &Target) -> std::path::PathBuf {
    let bogus = source.root.join("different-capture-fence.json");
    let mut changed: Value = serde_json::from_slice(&fs::read(&source.fence).unwrap()).unwrap();
    changed["source_manifest_sha256"] = hex(&digest(b"different capture")).into();
    fs::write(&bogus, serde_json::to_vec(&changed).unwrap()).unwrap();
    assert!(matches!(
        target.open_with_inputs(
            source,
            source.manifest,
            &bogus,
            BUDGET,
            target.objects.clone()
        ),
        Err(Error::Unproved(_))
    ));
    bogus
}

async fn check_reencoded_fence(source: &Synthetic, target: &Target) {
    let reencoded = source.root.join("reencoded-capture-fence.json");
    let original: Value = serde_json::from_slice(&fs::read(&source.fence).unwrap()).unwrap();
    fs::write(&reencoded, serde_json::to_vec_pretty(&original).unwrap()).unwrap();
    let changed_bytes = target
        .open_with_inputs(
            source,
            source.manifest,
            &reencoded,
            BUDGET,
            target.objects.clone(),
        )
        .unwrap();
    assert!(matches!(
        changed_bytes.stage().await,
        Err(Error::Conflict(_))
    ));
}

fn same_bucket_at_other_endpoint() -> ImportStorage {
    let same_bucket = std::env::var("CHECKLIST_7AB_S3_BUCKET").unwrap();
    ImportStorage::connect(
        "http://127.0.0.1:1",
        "us-east-1",
        "fixture",
        "fixture",
        None,
        &same_bucket,
    )
    .unwrap()
}

#[tokio::test]
async fn persistent_budget_refuses_repeated_multipart_attempts_before_the_limit() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable-budget");
    let too_small = services.target().await;
    assert!(matches!(
        too_small.open_with_budget(&source, 1).stage().await,
        Err(Error::StagingBudget)
    ));
    assert_eq!(
        too_small
            .scalar::<i64>("SELECT count(*) FROM checklist.move_import")
            .await,
        0
    );

    let clean = services.target().await;
    clean.open(&source).project().await.unwrap();
    let limit = clean
        .scalar::<i64>("SELECT reserved_bytes+1 FROM checklist.move_import")
        .await;
    let target = services.target().await;
    let file = fs::read_dir(source.bundle.join("managed"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let original = source.root.join("original-managed-bytes");
    let bad_size = fs::metadata(&file).unwrap().len();
    fs::rename(&file, &original).unwrap();
    fs::write(&file, vec![b'A'; bad_size as usize]).unwrap();
    let reservation = "SELECT reserved_bytes FROM checklist.move_import";
    let pending_upload = "SELECT upload_id IS NOT NULL FROM checklist.move_import_objects";
    for attempt in 0..2 {
        assert!(matches!(
            target.open_with_budget(&source, limit).stage().await,
            Err(Error::Conflict(_))
        ));
        assert!(target.scalar::<bool>(pending_upload).await);
        if attempt == 0 {
            check_lost_multipart_id(&target, &source, limit).await;
        }
    }
    let charged = target.scalar::<i64>(reservation).await;
    fs::rename(&file, source.root.join("failed-managed-bytes")).unwrap();
    fs::rename(&original, &file).unwrap();
    // A refused charge keeps the upload ID, so the next resume is refused too.
    for _ in 0..2 {
        assert!(matches!(
            target.open_with_budget(&source, limit).stage().await,
            Err(Error::StagingBudget)
        ));
        assert!(target.scalar::<bool>(pending_upload).await);
        assert_eq!(target.scalar::<i64>(reservation).await, charged);
    }
    assert!(charged < limit);
    assert_eq!(target.mode().await, "importing");
    source.verify_source_unchanged();
}

async fn check_lost_multipart_id(target: &Target, source: &Synthetic, limit: i64) {
    let pending = "checklist:multipart-initiation-pending";
    let read_id = "SELECT upload_id FROM checklist.move_import_objects";
    let known = target.scalar::<String>(read_id).await;
    assert_ne!(known, pending);
    let set_id = "UPDATE checklist.move_import_objects SET upload_id=$1 WHERE upload_id=$2";
    assert_eq!(
        sqlx::query(set_id)
            .bind(pending)
            .bind(&known)
            .execute(&target.pool)
            .await
            .unwrap()
            .rows_affected(),
        1
    );
    assert!(
        target
            .open_with_budget(source, limit)
            .stage()
            .await
            .unwrap_err()
            .to_string()
            .contains("Garage multipart initiation outcome")
    );
    assert_eq!(target.scalar::<String>(read_id).await, pending);
    assert_eq!(
        sqlx::query(set_id)
            .bind(known)
            .bind(pending)
            .execute(&target.pool)
            .await
            .unwrap()
            .rows_affected(),
        1
    );
}

#[tokio::test]
async fn exact_decimal_and_large_review_survive_real_sqlite_export() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable-exact-numbers");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();

    let review: bool = target
        .scalar(
            "SELECT octet_length(details::text)>262144
            AND details::jsonb#>'{evidence_measures,0}'='1.2345678901234568'::jsonb
            AND details::jsonb#>'{evidence_measures,1}'='123'::jsonb
         FROM checklist.reviews WHERE id='fictional-review'",
        )
        .await;
    let hold: bool = target
        .scalar(
            "SELECT state='expired'
            AND expires_at='2026-12-01T20:00:00.123457Z'::timestamptz
            AND details::jsonb->'expires_at'='1796155200.1234566'::jsonb
         FROM checklist.storage_holds WHERE id='fictional-expiring-hold'",
        )
        .await;
    let split: bool = target
        .scalar(
            "SELECT convert_from(string_agg(p.data,''::bytea ORDER BY p.ordinal),'UTF8')::jsonb
             #>'{data,evidence_measures}'='[123,1.2345678901234568]'::jsonb
         FROM checklist.commands c JOIN checklist.payload_parts p ON p.payload_id=c.payload_id
         WHERE c.command_id='00000000-0000-4000-8000-00000000009e'",
        )
        .await;
    let event: bool = target
        .scalar(
            "SELECT payload::jsonb#>'{evidence_measures,0}'='1.2345678901234568'::jsonb
         FROM checklist.events WHERE id='fictional-export-event'",
        )
        .await;
    let inline: bool = target
        .scalar(
            "SELECT result::jsonb#>'{data,evidence_measures,0}'='1.2345678901234568'::jsonb
            AND replay_until='2026-12-31T20:00:00.123457Z'::timestamptz
         FROM checklist.commands WHERE command_id='00000000-0000-4000-8000-00000000009d'",
        )
        .await;
    assert!(review && hold && split && event && inline);
    source.verify_source_unchanged();
}
