//! 7Ab on disposable PostgreSQL and Garage, with a real 7Aa SQLite export.

#[path = "move_import/archive.rs"]
mod archive;
#[path = "move_import/fixture.rs"]
mod fixture;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "move_import/review_findings.rs"]
mod review_findings;
#[path = "move_import/storage_history.rs"]
mod storage_history;

use checklist_store_records::importer::{
    CutoverApproval, Digest, Error, Importer, IndependentVerification, Signed,
};
use fixture::{Key, Services, Synthetic, Target};

#[tokio::test]
async fn exact_capture_resume_and_conflicting_receipts() {
    let Some(services) = Services::load() else {
        return;
    };
    let synthetic = Synthetic::exported(&services);
    let target = services.target().await;
    let importer = target.open(&synthetic);
    let broken = synthetic.bundle.join("records/records--tag.ndjson");
    let kept = synthetic.root.join("original-tag-stream");
    std::fs::rename(&broken, &kept).unwrap();
    std::fs::write(&broken, b"interrupted transfer").unwrap();

    let refusal = importer
        .stage()
        .await
        .expect_err("damaged stream must stop import");
    assert!(
        matches!(refusal, Error::Invalid(_) | Error::Conflict(_)),
        "{refusal:?}"
    );
    let committed: i64 = target
        .scalar::<i64>("SELECT count(*) FROM checklist.move_import_parts")
        .await;
    assert!(committed > 0);
    assert_eq!(target.mode().await, "importing");
    std::fs::rename(&broken, synthetic.root.join("interrupted-tag-stream")).unwrap();
    std::fs::rename(&kept, &broken).unwrap();

    let retry = target.open(&synthetic);
    retry.stage().await.unwrap();
    let complete: i64 = target
        .scalar::<i64>("SELECT count(*) FROM checklist.move_import_parts")
        .await;
    assert!(complete > committed);
    retry.stage().await.unwrap();
    assert_eq!(
        complete,
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.move_import_parts")
            .await
    );
    assert_eq!(target.mode().await, "importing");
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.projects")
            .await,
        0
    );
    synthetic.verify_source_unchanged();

    check_capture_conflicts(&services, &target, &synthetic).await;
}

#[tokio::test]
async fn tagged_capture_preserves_signed_sort_order() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "exportable-tags");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();
    let order: i64 = target
        .scalar("SELECT sort_order FROM checklist.tags WHERE id='fictional-tag'")
        .await;
    assert_eq!(order, -9_007_199_254_740_993);
    source.verify_source_unchanged();
}

#[tokio::test]
async fn unrecognized_move_events_are_inert_or_refused() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "unknown-event-redacted");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();
    assert!(
        target
            .scalar::<bool>(
                "SELECT visibility='owner' AND visibility_key IS NULL
        FROM checklist.events WHERE id='unknown-event'"
            )
            .await
    );
    for case in [
        "unknown-event-unredacted",
        "unknown-event-extra-field",
        "unknown-event-wrong-flag",
    ] {
        let source = Synthetic::projection(&services, case);
        let target = services.target().await;
        assert_eq!(
            target.open(&source).project().await,
            Err(Error::Unproved("unknown event redaction"))
        );
        assert_eq!(target.mode().await, "importing");
    }
}

#[tokio::test]
async fn replay_clock_starts_at_cutover_only_for_unproved_live_receipts() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "replay-cutover");
    let mut target = services.target().await;
    require_unbounded_durable_import_transactions(&mut target).await;
    let importer = target.open(&source);
    importer.project().await.unwrap();
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.commands WHERE replay_until IS NULL")
            .await,
        5
    );
    assert!(
        target
            .scalar::<bool>("SELECT interruption_replay_until='infinity' FROM checklist.operations")
            .await
    );
    let owner = Key::new();
    let verifier = Key::new();
    target.seed_owner(&owner).await;
    let (_, binding) = importer.begin_verification([0x43; 32]).await.unwrap();
    let proof = verifier.signed(
        "independent-verification",
        target.verification(&source, importer.snapshot(), binding),
    );
    let approval = owner.signed("owner-cutover-approval", target.approval(&proof));
    source
        .promote(&importer, &verifier, &proof, &approval)
        .await
        .unwrap();
    assert_cutover_replay_deadlines(&target).await;
}

async fn require_unbounded_durable_import_transactions(target: &mut Target) {
    sqlx::raw_sql(
        "CREATE FUNCTION public.require_move_policy() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF current_setting('synchronous_commit') <> 'on'
                 OR current_setting('statement_timeout') <> '0'
                 OR current_setting('transaction_timeout') <> '0'
                 OR current_setting('lock_timeout') <> '0' THEN
                 RAISE EXCEPTION 'incorrect move transaction settings';
             END IF;
             IF current_setting('idle_in_transaction_session_timeout') <> '0'
                 OR current_setting('idle_session_timeout') <> '0'
                 OR current_setting('client_connection_check_interval') <> '0' THEN
                 RAISE EXCEPTION 'incorrect move session settings';
             END IF;
             RETURN NEW;
         END $$;
         CREATE CONSTRAINT TRIGGER require_move_policy AFTER INSERT OR UPDATE ON checklist.move_import
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION public.require_move_policy()",
    )
    .execute(&target.pool)
    .await
    .unwrap();
    let options = target.pool.connect_options().as_ref().clone().options([
        ("synchronous_commit", "off"),
        ("statement_timeout", "500ms"),
        ("transaction_timeout", "750ms"),
        ("lock_timeout", "500ms"),
        ("idle_in_transaction_session_timeout", "500ms"),
        ("idle_session_timeout", "1min"),
        ("client_connection_check_interval", "1s"),
        ("tcp_user_timeout", "500ms"),
        ("tcp_keepalives_idle", "5s"),
        ("tcp_keepalives_interval", "5s"),
        ("tcp_keepalives_count", "4"),
    ]);
    target.pool.close().await;
    target.pool = sqlx::PgPool::connect_with(options).await.unwrap();
    assert_eq!(
        target.scalar::<String>("SHOW synchronous_commit").await,
        "off"
    );
    assert_eq!(
        target.scalar::<String>("SHOW statement_timeout").await,
        "500ms"
    );
}

async fn assert_cutover_replay_deadlines(target: &Target) {
    for (query, expected) in [
        ("SELECT count(*) FROM checklist.commands WHERE state='succeeded' AND
          replay_until=(SELECT promoted_at FROM checklist.promotion_boundary) + interval '720 hours'", 3),
        ("SELECT count(*) FROM checklist.commands WHERE state='succeeded' AND
          replay_until='2026-12-31T20:00:00Z'", 1),
        ("SELECT count(*) FROM checklist.commands WHERE state IN ('expired','accepted') AND replay_until IS NULL", 2),
        ("SELECT count(*) FROM checklist.operations WHERE interruption_replay_until=
          (SELECT promoted_at FROM checklist.promotion_boundary) + interval '720 hours'", 1),
    ] {
        assert_eq!(target.scalar::<i64>(query).await, expected, "{query}");
    }
}

async fn check_capture_conflicts(services: &Services, target: &Target, synthetic: &Synthetic) {
    let other = Synthetic::projection(services, "normal");
    assert!(matches!(
        target.open(&other).stage().await,
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        target.open_with_digest(synthetic, [0x22; 32]),
        Err(Error::Conflict(_))
    ));

    let conflicting = Synthetic::projection(services, "conflicting-receipt");
    let isolated = services.target().await;
    assert!(matches!(
        isolated.open(&conflicting).stage().await,
        Err(Error::Conflict(_))
    ));
    assert_eq!(isolated.mode().await, "importing");
    assert_eq!(
        isolated
            .scalar::<i64>("SELECT count(*) FROM checklist.commands")
            .await,
        0
    );
}

#[tokio::test]
async fn historical_effects_identity_links_and_signed_promotion() {
    let Some(services) = Services::load() else {
        return;
    };
    let synthetic = Synthetic::projection(&services, "normal");
    let target = services.target().await;
    let importer = target.open(&synthetic);
    let projected = importer.project().await.unwrap();
    assert_eq!(importer.project().await.unwrap(), projected);
    assert_eq!(target.mode().await, "read_only");
    let snapshot = importer.snapshot();

    check_historical_projection(&target).await;

    let owner = fixture::Key::new();
    let verifier = fixture::Key::new();
    let machine = fixture::Key::new();
    check_owner_continuity(&target, &synthetic, &importer, snapshot, &owner, &verifier).await;
    check_worker_continuity(
        &target, &synthetic, &importer, snapshot, &machine, &verifier,
    )
    .await;
    check_signed_promotion(&target, &synthetic, &importer, &owner, &verifier).await;
    assert_eq!(target.mode().await, "writable");
    synthetic.verify_source_unchanged();
}

async fn check_signed_promotion(
    target: &Target,
    synthetic: &Synthetic,
    importer: &Importer,
    owner: &Key,
    verifier: &Key,
) {
    let snapshot = importer.snapshot();
    let (_, binding) = importer.begin_verification([0x43; 32]).await.unwrap();
    let statement = target.verification(synthetic, snapshot, binding);
    let receipt = verifier.signed("independent-verification", statement);
    let approval = target.approval(&receipt);
    let invalid = verifier.signed("owner-cutover-approval", approval);
    assert!(matches!(
        synthetic
            .promote(importer, verifier, &receipt, &invalid)
            .await,
        Err(Error::Unproved(_))
    ));
    assert_eq!(target.mode().await, "read_only");
    assert!(
        target
            .scalar::<bool>("SELECT promoted_at IS NULL FROM checklist.promotion_boundary")
            .await
    );
    synthetic.verify_source_unchanged();
    let approval = owner.signed("owner-cutover-approval", target.approval(&receipt));
    let rebound =
        refuse_prior_verification(target, synthetic, importer, verifier, &receipt, &approval).await;
    let receipt = verifier.signed(
        "independent-verification",
        target.verification(synthetic, snapshot, rebound),
    );
    let mut decision = target.approval(&receipt);
    decision.expires_at = "2000-01-01T00:00:00Z".into();
    let approval = owner.signed("owner-cutover-approval", decision);
    synthetic
        .promote(importer, verifier, &receipt, &approval)
        .await
        .unwrap();
    assert_eq!(
        synthetic
            .promote(importer, verifier, &receipt, &approval)
            .await,
        Err(Error::Fenced)
    );
}

async fn refuse_prior_verification(
    target: &Target,
    synthetic: &Synthetic,
    importer: &Importer,
    verifier: &Key,
    receipt: &Signed<IndependentVerification>,
    approval: &Signed<CutoverApproval>,
) -> Digest {
    let marker = "SELECT details::text FROM checklist.internal_receipts
                  WHERE family='move_verification'";
    let before = target.scalar::<String>(marker).await;
    assert!(matches!(
        importer.begin_verification([0; 32]).await,
        Err(Error::Unproved(_))
    ));
    assert_eq!(target.scalar::<String>(marker).await, before);
    let (_, rebound) = importer.begin_verification([0x43; 32]).await.unwrap();
    assert!(matches!(
        synthetic
            .promote(importer, verifier, receipt, approval)
            .await,
        Err(Error::Unproved("current verification run and namespace"))
    ));
    rebound
}

async fn check_historical_projection(target: &Target) {
    for (sql, expected) in [
        (
            "SELECT event_head FROM checklist.installation",
            9_007_199_254_740_993,
        ),
        ("SELECT count(*) FROM checklist.events_default", 0),
        ("SELECT count(*) FROM checklist.event_ids", 1),
        ("SELECT storage_order FROM checklist.projects", -4),
    ] {
        assert_eq!(target.scalar::<i64>(sql).await, expected, "{sql}");
    }
    for (sql, expected) in [
        ("SELECT state FROM checklist.deliveries", "quarantined"),
        (
            "SELECT external_outcome FROM checklist.deliveries",
            "unknown",
        ),
        (
            "SELECT origin FROM checklist.request_responses",
            "legacy_human",
        ),
        ("SELECT state FROM checklist.sessions", "fenced"),
        (
            "SELECT interruption_code FROM checklist.operations",
            "OPERATION_INTERRUPTED",
        ),
        (
            "SELECT state FROM checklist.commands WHERE state='accepted'",
            "accepted",
        ),
    ] {
        assert_eq!(target.scalar::<String>(sql).await, expected, "{sql}");
    }
    for (sql, expected) in [
        ("SELECT count(*) FROM checklist.worker_jobs", 0),
        ("SELECT count(*) FROM checklist.project_grants", 0),
        ("SELECT count(*) FROM checklist.owner_proofs", 0),
        (
            "SELECT count(*) FROM checklist.backup_retention_confirmations",
            0,
        ),
        (
            "SELECT count(*) FROM checklist.object_references WHERE active",
            1,
        ),
        ("SELECT count(*) FROM checklist.legacy_command_ids", 4),
    ] {
        assert_eq!(target.scalar::<i64>(sql).await, expected, "{sql}");
    }
}

async fn check_owner_continuity(
    target: &Target,
    synthetic: &Synthetic,
    importer: &Importer,
    snapshot: Digest,
    owner: &Key,
    verifier: &Key,
) {
    target.seed_owner(owner).await;
    let link = target.owner_link(synthetic, snapshot, "legacy-owner");
    let accept = owner.signature("legacy-identity-acceptance", &link);
    let bad_signed = owner.signed("legacy-identity-continuity", link);
    assert!(matches!(
        importer
            .link_identity(verifier.public(), &bad_signed, &accept)
            .await,
        Err(Error::Unproved(_))
    ));
    let link = target.owner_link(synthetic, snapshot, "legacy-owner");
    let signed = verifier.signed("legacy-identity-continuity", link);
    importer
        .link_identity(verifier.public(), &signed, &accept)
        .await
        .unwrap();
    importer
        .link_identity(verifier.public(), &signed, &accept)
        .await
        .unwrap();

    let alias = target.owner_link(synthetic, snapshot, "legacy-owner-alias");
    let accept = owner.signature("legacy-identity-acceptance", &alias);
    let signed_alias = verifier.signed("legacy-identity-continuity", alias);
    assert!(matches!(
        importer
            .link_identity(verifier.public(), &signed_alias, &accept)
            .await,
        Err(Error::Conflict(_))
    ));
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.legacy_principal_bindings")
            .await,
        1
    );
}

async fn check_worker_continuity(
    target: &Target,
    synthetic: &Synthetic,
    importer: &Importer,
    snapshot: Digest,
    machine: &Key,
    verifier: &Key,
) {
    let worker_link = target.worker_link(synthetic, snapshot);
    let acceptance = machine.signature("legacy-identity-acceptance", &worker_link);
    let worker_signed = verifier.signed("legacy-identity-continuity", worker_link);
    assert!(matches!(
        importer
            .link_identity(verifier.public(), &worker_signed, &acceptance)
            .await,
        Err(Error::Unproved(_))
    ));
    target.seed_worker(machine).await;
    assert!(matches!(
        importer
            .link_identity(verifier.public(), &worker_signed, &acceptance)
            .await,
        Err(Error::Unproved(_))
    ));
    target.seed_worker_machine_grant().await;
    importer
        .link_identity(verifier.public(), &worker_signed, &acceptance)
        .await
        .unwrap();
}

#[tokio::test]
async fn contradictory_anchor_leaves_destination_unprojected() {
    let Some(services) = Services::load() else {
        return;
    };
    let synthetic = Synthetic::projection(&services, "bad-anchor");
    let target = services.target().await;
    let importer = target.open(&synthetic);
    assert!(matches!(importer.project().await, Err(Error::Unproved(_))));
    assert_eq!(target.mode().await, "importing");
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.operations")
            .await,
        0
    );
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.promotion_boundary")
            .await,
        0
    );
    synthetic.verify_source_unchanged();
}

#[tokio::test]
async fn backup_commit_proof_preserves_the_original_result_and_retired_error() {
    let Some(services) = Services::load() else {
        return;
    };
    let synthetic = Synthetic::projection(&services, "committed-backup");
    let target = services.target().await;
    target.open(&synthetic).project().await.unwrap();
    assert_eq!(
        target
            .scalar::<String>("SELECT state FROM checklist.operations")
            .await,
        "succeeded"
    );
    assert!(
        target
            .scalar::<bool>(
                "SELECT c.state='expired' AND c.receipt_kind='operation_error'
         FROM checklist.operations o JOIN checklist.commands c
           ON c.principal=o.principal AND c.command_id=o.error_command_id",
            )
            .await
    );
    assert_eq!(
        target
            .scalar::<String>("SELECT state FROM checklist.backup_generations")
            .await,
        "historical"
    );
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.cleanup_backup_generations")
            .await,
        0
    );
    synthetic.verify_source_unchanged();

    let foreign = Synthetic::projection(&services, "foreign-backup");
    let isolated = services.target().await;
    assert!(matches!(
        isolated.open(&foreign).project().await,
        Err(Error::Conflict(_))
    ));
    assert_eq!(isolated.mode().await, "importing");
    foreign.verify_source_unchanged();
}

#[tokio::test]
async fn settled_media_deletion_keeps_pages_and_audit_without_a_live_round() {
    let Some(services) = Services::load() else {
        return;
    };
    let synthetic = Synthetic::projection(&services, "settled-deletion");
    let target = services.target().await;
    target.open(&synthetic).project().await.unwrap();
    assert!(target.scalar::<bool>(
        "SELECT revision=1 AND state='tombstone' AND details='{}' FROM checklist.media_records",
    ).await);
    assert!(
        target
            .scalar::<bool>(
                "SELECT task_id IS NULL AND media_round_id='fictional-deleted-round'
             AND legacy_backup_seen_rowid=82 AND last_backup_proof_order IS NULL
         FROM checklist.storage_jobs",
            )
            .await
    );
    assert!(
        target
            .scalar::<bool>(
                "SELECT first_item=0 AND item_count=1 AND legacy_copy_retry_consumed
         FROM checklist.storage_job_descriptor_pages",
            )
            .await
    );
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.storage_job_items")
            .await,
        3
    );
    assert_eq!(target.scalar::<String>(
        "SELECT descriptor->>'attachment_id' FROM checklist.storage_job_items WHERE section='kept_attachments'",
    ).await, "fictional-attachment");
    synthetic.verify_source_unchanged();
}

#[tokio::test]
async fn verified_application_restore_stays_fenced_and_revokes_old_authority() {
    let Some(services) = Services::load() else {
        return;
    };
    let synthetic = Synthetic::projection(&services, "normal");
    let target = services.target().await;
    target.open(&synthetic).project().await.unwrap();
    let owner = fixture::Key::new();
    let machine = fixture::Key::new();
    let verifier = fixture::Key::new();
    target.seed_owner(&owner).await;
    target.seed_worker(&machine).await;
    target.seed_worker_machine_grant().await;
    let statement = target.restore_statement();
    let proof = verifier.signed("isolated-application-restore", statement);
    assert!(matches!(
        target.restore(&verifier, &proof).await,
        Err(Error::Fenced)
    ));
    assert_eq!(target.mode().await, "read_only");

    target.fence_for_restore().await;
    assert!(matches!(
        target.restore(&owner, &proof).await,
        Err(Error::Unproved(_))
    ));
    let actual = target.restore(&verifier, &proof).await.unwrap();
    assert_eq!(actual.incarnation, proof.statement.destination_incarnation);
    assert_eq!(target.restore(&verifier, &proof).await.unwrap(), actual);
    assert_eq!(target.mode().await, "fenced");
    check_restored_authority(&target).await;
    synthetic.verify_source_unchanged();
}

async fn check_restored_authority(target: &Target) {
    assert_eq!(
        target
            .scalar::<i64>("SELECT authority_epoch FROM checklist.installation")
            .await,
        2
    );
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.issuer_keys WHERE revoked_at IS NULL")
            .await,
        0
    );
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.project_grants WHERE revoked_at IS NULL")
            .await,
        0
    );
    assert_eq!(
        target
            .scalar::<i64>(
                "SELECT count(*) FROM checklist.identity_token_families WHERE revoked_at IS NULL",
            )
            .await,
        0
    );
    assert_eq!(
        target
            .scalar::<String>("SELECT state FROM checklist.sessions")
            .await,
        "fenced"
    );
    assert_eq!(
        target
            .scalar::<String>(
                "SELECT state FROM checklist.internal_receipts WHERE family='application_restore'",
            )
            .await,
        "fenced"
    );
}

#[tokio::test]
async fn real_7aa_export_projects_tickets_events_and_objects() {
    let Some(services) = Services::load() else {
        return;
    };
    let synthetic = Synthetic::projection(&services, "exportable");
    let target = services.target().await;
    target.open(&synthetic).project().await.unwrap();
    assert_eq!(target.mode().await, "read_only");
    assert_eq!(
        target
            .scalar::<String>("SELECT title FROM checklist.tickets")
            .await,
        "Fictional ticket"
    );
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.object_references WHERE active")
            .await,
        1
    );
    assert_eq!(
        target
            .scalar::<i64>("SELECT event_head FROM checklist.installation")
            .await,
        9_007_199_254_740_993
    );
    assert_eq!(
        target
            .scalar::<i64>("SELECT count(*) FROM checklist.worker_jobs")
            .await,
        0
    );
    synthetic.verify_source_unchanged();
}
