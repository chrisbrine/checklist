use super::fixture::{Services, Synthetic, Target};

#[path = "object_batches.rs"]
mod object_batches;

#[tokio::test]
async fn object_references_keep_all_media_versions_on_exact_original() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "object-references");
    let target = services.target().await;
    target.open(&source).project().await.unwrap();
    assert_live_link_projection(&target).await;
    let edges = target.scalar::<serde_json::Value>(
        "SELECT jsonb_agg(jsonb_build_array(r.ref_kind,r.ref_id,r.active) ORDER BY r.ref_kind)
         FROM checklist.object_references r
         JOIN checklist.object_references a ON a.object_id=r.object_id
            AND a.ref_kind='attachment' AND a.ref_id='fictional-attachment' AND a.representation='original'
         WHERE r.ref_kind LIKE 'media_%' AND r.representation='original'
            AND (r.project_id,r.ticket_id)=(a.project_id,a.ticket_id)",
    ).await;
    assert_eq!(
        edges,
        serde_json::json!([
            ["media_candidate", "ref-candidate", true],
            ["media_intake", "ref-intake", false],
            ["media_intake_row", "ref-row", true],
            ["media_item_target", "ref-target", true],
            ["media_owner_decision", "ref-decision", false],
            ["media_round_manifest", "ref-manifest", false],
        ])
    );
    assert!(
        target.scalar::<bool>(
            "SELECT o.hold AND EXISTS (
                 SELECT FROM checklist.storage_holds h WHERE h.object_id=o.id AND h.id='ref-hold')
             AND (SELECT count(*) FROM checklist.object_references)=12
             AND (SELECT count(*) FROM checklist.objects)=3
             AND EXISTS (SELECT FROM checklist.storage_job_items WHERE job_id='ref-cleanup'
                         AND ordinal=0 AND object_id=o.id)
             AND EXISTS (SELECT FROM checklist.storage_job_items WHERE job_id='ref-cleanup'
                         AND ordinal=1 AND object_id IS NULL)
             AND EXISTS (SELECT FROM checklist.storage_job_items i JOIN checklist.object_references r
                         ON r.object_id=i.object_id AND r.ref_kind='attachment' AND r.ref_id=a.ref_id
                         AND r.representation='preview' WHERE i.job_id='ref-preview-job')
             AND EXISTS (SELECT FROM checklist.cleanup_previews p WHERE p.id='ref-cleanup-preview'
                         AND p.details#>>'{attachment_ids,0}'=a.ref_id)
             FROM checklist.objects o JOIN checklist.object_references a ON a.object_id=o.id
                AND a.ref_kind='attachment' AND a.ref_id='fictional-attachment' AND a.representation='original'",
        ).await
    );
    assert_request_artifacts(&target).await;
    source.verify_source_unchanged();
}

async fn assert_live_link_projection(target: &Target) {
    assert!(
        target
            .scalar::<bool>("SELECT count(*)=1 AND bool_and(
                project_id='fictional-project' AND round_id='ref-round' AND task_id='fictional-ticket'
                AND linked_at='-infinity' AND unlinked_at IS NULL AND ref_count=2)
                FROM checklist.media_terminal_links")
            .await
    );
    assert!(
        target
            .scalar::<bool>(
                "SELECT bool_and(r.linked_at=o.created_at) FROM checklist.object_references r
                           JOIN checklist.objects o ON o.id=r.object_id"
            )
            .await
    );
}

async fn assert_request_artifacts(target: &Target) {
    assert!(
        target.scalar::<bool>(
            "SELECT encode(q.target_digest,'hex')=encode(o.sha256,'hex') AND
                (SELECT count(*) FROM checklist.object_references r WHERE r.object_id=o.id AND NOT r.active
                 AND (r.ref_kind,r.ref_id) IN (('manifest','ref-work-manifest'),
                     ('request','fictional-request'),('request_response','fictional-answer')))=3
             FROM checklist.human_requests q
             JOIN checklist.object_references a ON (q.project_id,q.target_attachment_id,q.task_id)=
                (a.project_id,a.ref_id,a.ticket_id) AND a.ref_kind='attachment' AND a.representation='original'
             JOIN checklist.objects o ON o.id=a.object_id WHERE q.id='fictional-request'",
        ).await
    );
}

#[tokio::test]
async fn managed_loss_and_ordinary_cleanup_history_survive_projection() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "storage-history");
    let target = services.target().await;
    let importer = target.open(&source);
    let digest = importer.project().await.unwrap();
    assert_eq!(digest, importer.project().await.unwrap());
    assert_loss_and_inline(&target).await;
    assert_paged_and_archive(&target).await;
    assert_retained_managed_history(&target).await;
    source.verify_source_unchanged();
}

async fn assert_retained_managed_history(target: &Target) {
    assert!(
        target
            .scalar::<bool>(
                "SELECT r.active AND r.representation='final:original' AND o.state='available'
             AND o.ticket_id='fictional-ticket' AND i.object_id=o.id AND encode(o.sha256,'hex')=i.descriptor->>'sha256'
         FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
         JOIN checklist.storage_job_items i ON i.job_id=r.ref_id AND i.section='objects'
         WHERE r.ref_kind='storage_job' AND r.ref_id='fictional-finalized'",
            )
            .await
    );
    assert!(
        target
            .scalar::<bool>(
                "SELECT c.state='historical' AND (c.details->>'object_count')::int=0
             AND EXISTS (SELECT FROM checklist.move_import_objects o
                         WHERE encode(o.digest,'hex')=c.details->>'sha256' AND o.verified)
             AND NOT EXISTS (SELECT FROM checklist.backup_generations)
         FROM checklist.internal_receipts c WHERE c.id='backup-historical-catalog:fictional'",
            )
            .await
    );
    assert!(
        target
            .scalar::<bool>(
                "SELECT h.first_receipt_id IS NULL AND r.state='unresolved'
             AND r.details->>'receipt_id'='fictional-retired-receipt'
         FROM checklist.project_cleanup_heads h JOIN checklist.internal_receipts r USING(project_id)
         WHERE r.family='legacy_cleanup_first'",
            )
            .await
    );
}

#[tokio::test]
async fn media_cleanup_carries_totals_and_inline_or_paged_descriptors() {
    let Some(services) = Services::load() else {
        return;
    };
    for case in ["settled-deletion", "settled-deletion-inline"] {
        let source = Synthetic::projection(&services, case);
        let target = services.target().await;
        target.open(&source).project().await.unwrap();
        assert!(target.scalar::<bool>(
            "SELECT j.selected_bytes=17 AND j.retained_bytes=0 AND j.cleared_bytes=17
                 AND j.processed_count=1 AND j.item_count=1 AND j.summary='{\"removed_bytes\":17}'
                 AND j.legacy_backup_seen_rowid=82 AND f.state='moved'
                 AND f.size=17 AND i.size=17 AND f.sha256=i.sha256
                 AND encode(f.sha256,'hex')=f.descriptor->>'sha256'
             FROM checklist.storage_jobs j JOIN checklist.storage_job_items f ON f.job_id=j.id AND f.section='files'
             JOIN checklist.storage_job_items i ON i.job_id=j.id AND i.section='initial_files' AND i.ordinal=f.ordinal",
        ).await, "{case}");
        source.verify_source_unchanged();
    }
}

async fn assert_loss_and_inline(target: &Target) {
    assert!(target.scalar::<bool>(
        "SELECT id LIKE 'storage-managed-loss:%' AND project_id='fictional-project' AND task_id='fictional-ticket'
             AND state='historical' AND details->>'relative_path'='objects/missing-preview'
             AND (details->>'last_known_size')::int=17
         FROM checklist.workflow_records WHERE family='legacy_managed_loss'",
    ).await);
    assert!(target.scalar::<bool>(
        "SELECT legacy_backup_seen_rowid=123 AND legacy_copy_retry_consumed AND last_backup_proof_order IS NULL
             AND selected_bytes=9007199254740993 AND retained_bytes=23 AND cleared_bytes=17
             AND item_count=1 AND processed_count=1 AND last_error_code='FICTIONAL_ERROR'
             AND summary='{\"removed_bytes\":17}'
         FROM checklist.storage_jobs WHERE id='fictional-inline'",
    ).await);
    assert!(target.scalar::<bool>(
        "SELECT size=17 AND encode(sha256,'hex')=descriptor->>'sha256' AND state='removed' AND object_id IS NULL
         FROM checklist.storage_job_items WHERE job_id='fictional-inline' AND section='objects' AND ordinal=0",
    ).await);
}

async fn assert_paged_and_archive(target: &Target) {
    assert!(target.scalar::<bool>(
        "SELECT descriptor_page_generation='fictional-generation' AND item_count=2 AND state='quarantined'
         FROM checklist.storage_jobs WHERE id='fictional-paged'",
    ).await);
    assert!(target.scalar::<bool>(
        "SELECT p.legacy_backup_seen_rowid=125 AND p.legacy_copy_retry_consumed AND p.last_backup_proof_order IS NULL
             AND i.size=18 AND encode(i.sha256,'hex')=i.descriptor->>'sha256'
         FROM checklist.storage_job_descriptor_pages p JOIN checklist.storage_job_items i
           ON i.job_id=p.job_id AND i.ordinal=p.first_item AND i.section='objects'
         WHERE p.job_id='fictional-paged' AND p.first_item=1",
    ).await);
    assert!(target.scalar::<bool>(
        "SELECT j.kind='archive_cleanup' AND j.legacy_backup_seen_rowid=124 AND NOT j.legacy_copy_retry_consumed
             AND j.cleared_bytes=17 AND j.created_at=to_timestamp(1796155200)
             AND j.details->>'cleanup_preview_id'='fictional-preview' AND i.size=17
             AND encode(i.sha256,'hex')=i.descriptor->>'sha256' AND p.historical
         FROM checklist.storage_jobs j JOIN checklist.storage_job_items i ON j.id=i.job_id
         JOIN checklist.cleanup_previews p ON p.applied_job_id=j.id
         WHERE j.id='fictional-archive' AND i.section='originals' AND i.ordinal=0",
    ).await);
    assert!(
        target
            .scalar::<bool>(
                "SELECT NOT EXISTS(SELECT FROM checklist.storage_jobs WHERE id='fictional-cursor')
             AND NOT EXISTS(SELECT FROM checklist.worker_jobs)",
            )
            .await
    );
}
