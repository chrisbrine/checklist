use super::*;
use backup_records::Selection;
use checklist_domain::identity::Digest;

pub(crate) async fn count_prune() {
    let g = Gear::new().await;
    ticket(&g.f.pool, "count-prune", 300).await;
    g.object("count-prune", b"managed bytes for recovery").await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let backups = g.backup_root.join("system/backups");
    let ids = seed_encrypted_generations(&g, &service, &backups).await;
    let [old, middle, newest] = ids.try_into().unwrap();

    prune_generation(&g, &backups, newest, old).await;
    assert!(backups.join(middle.to_string()).is_dir());
    assert!(backups.join(newest.to_string()).is_dir());
    let trigger = set_prune_count(&g, &service).await;
    prune_generation(&g, &backups, trigger, middle).await;
    let mut remaining = tokio::fs::read_dir(backups).await.unwrap();
    assert_eq!(
        remaining.next_entry().await.unwrap().unwrap().file_name(),
        newest.to_string().as_str()
    );
    assert!(remaining.next_entry().await.unwrap().is_none());
    assert_sealed_object_store(&g.backup_root, 1);
}

pub(crate) async fn incomplete_prune() {
    let g = Gear::new().await;
    ticket(&g.f.pool, "incomplete-prune", 300).await;
    g.object("incomplete-prune", b"managed bytes for incomplete recovery")
        .await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (generation, lease, run) = backup_start(&g, &service).await;
    g.capture.begin(generation).await.unwrap();
    backup_finish(&g, generation, &lease, &run, 1).await;
    let id = generation.to_string();
    // Keep the sealed manifest and exact locator of an incomplete generation.
    sqlx::query(
        "UPDATE checklist.backup_generations SET state='incomplete',object_count=NULL,
         cleanup_proof_order=NULL,verified_at=NULL,completed_at=NULL WHERE id=$1",
    )
    .bind(&id)
    .execute(&g.f.pool)
    .await
    .unwrap();

    let intent = admit_incomplete_prune(&g, &id).await;
    assert_manifest_replays_after_obstacle(&g, generation, &intent).await;
}

fn assert_age_file(path: &std::path::Path) {
    let metadata = std::fs::metadata(path).unwrap();
    assert!(metadata.is_file() && metadata.len() > 0);
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    let data = std::fs::read(path).unwrap();
    assert!(data.starts_with(b"age-encryption.org/v1\n"));
}

fn assert_sealed_object_store(backup_root: &std::path::Path, expected_count: usize) {
    let mut found = 0usize;
    for obj_dir in std::fs::read_dir(backup_root.join("system/objects")).unwrap() {
        for file in std::fs::read_dir(obj_dir.unwrap().path()).unwrap() {
            assert_age_file(&file.unwrap().path());
            found += 1;
        }
    }
    assert_eq!(found, expected_count);
}

fn assert_encrypted_generation(
    backup_root: &std::path::Path,
    backups: &std::path::Path,
    operation: Uuid,
) {
    let generation = backups.join(operation.to_string());
    for kind in ["database", "manifest"] {
        let mut entries = std::fs::read_dir(generation.join(kind)).unwrap();
        assert_age_file(&entries.next().unwrap().unwrap().path());
        assert!(entries.next().is_none());
    }
    assert_sealed_object_store(backup_root, 1);
}

async fn prune_generation(g: &Gear, backups: &std::path::Path, trigger: Uuid, expected: Uuid) {
    let selection = Selection::Automatic(trigger);
    let mut tx = g.f.pool.begin().await.unwrap();
    let preview = backup_records::prune_preview(&mut tx, selection)
        .await
        .unwrap();
    assert_eq!(preview["prune_count"], 1);
    let digest = serde_json::from_value(preview["preview_sha256"].clone()).unwrap();
    let admitted = backup_records::admit_prune(&mut tx, selection, digest)
        .await
        .unwrap();
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].backup_id, expected.to_string());
    tx.commit().await.unwrap();
    let retired = g
        .capture
        .retire(expected, &admitted[0].intent)
        .await
        .unwrap();
    let replay = g
        .capture
        .retire(expected, &admitted[0].intent)
        .await
        .unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    api::finish_prune(&mut tx, retired).await.unwrap();
    api::finish_prune(&mut tx, replay).await.unwrap();
    tx.commit().await.unwrap();
    assert!(!backups.join(expected.to_string()).exists());
}

async fn set_prune_count(g: &Gear, service: &BackupRecords) -> Uuid {
    let before = {
        let mut tx = g.f.pool.begin().await.unwrap();
        let result = backup_records::prune_preview(&mut tx, Selection::Complete)
            .await
            .unwrap();
        assert_eq!(result["prune_count"], 0);
        serde_json::from_value::<Digest>(result["preview_sha256"].clone()).unwrap()
    };
    let args = json!({"backup_keep_count":1});
    let proof = sign_command(&g.f, Method::RetentionSet.name(), None, &args).await;
    let saved = backup_api::submit(
        service,
        &g.f.owner.access_token,
        None,
        Method::RetentionSet,
        &args,
        proof.mutation(),
    )
    .await
    .unwrap()
    .outcome;
    assert!(
        matches!(saved, ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data)))
        if data["backup_keep_count"] == 1)
    );
    let trigger = proof.headers.challenge_id;
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.worker_jobs WHERE kind=$1 AND target_id=$2 AND state='ready'",
    ).bind(backup_records::RETENTION_JOB_KIND).bind(trigger.to_string()).fetch_one(&g.f.pool).await.unwrap();
    assert_eq!(queued, 1);
    let mut tx = g.f.pool.begin().await.unwrap();
    let stale = backup_records::admit_prune(&mut tx, Selection::Complete, before).await;
    assert_eq!(stale.err().unwrap().code(), "BACKUP_PRUNE_PREVIEW_CHANGED");
    tx.rollback().await.unwrap();
    trigger
}

async fn assert_manifest_replays_after_obstacle(
    g: &Gear,
    generation: Uuid,
    intent: &serde_json::Value,
) {
    let id = generation.to_string();
    // An unlisted file blocks directory removal after the manifest is unlinked.
    let directory = g.backup_root.join("system/backups").join(&id);
    let manifest = g
        .backup_root
        .join(intent["manifest"]["key"].as_str().unwrap());
    assert!(manifest.is_file());
    let obstacle = directory.join("unlisted");
    tokio::fs::write(&obstacle, b"keep").await.unwrap();
    let error = g.capture.retire(generation, intent).await.err();
    assert!(matches!(error, Some(Error::Unproved)), "{error:?}");
    assert!(!manifest.exists());
    assert!(obstacle.is_file());

    tokio::fs::rename(obstacle, g.scratch.join("unlisted"))
        .await
        .unwrap();
    assert_retirement_replays(g, generation, intent, &directory).await;
}

async fn seed_encrypted_generations(
    g: &Gear,
    service: &BackupRecords,
    backups: &std::path::Path,
) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for _ in 0..3 {
        let (operation, lease, run) = backup_start(g, service).await;
        g.capture.begin(operation).await.unwrap();
        backup_finish(g, operation, &lease, &run, 1).await;
        assert_encrypted_generation(&g.backup_root, backups, operation);
        ids.push(operation);
    }
    ids
}

async fn admit_incomplete_prune(g: &Gear, id: &str) -> serde_json::Value {
    let selection = backup_records::Selection::IncompleteOnly;
    let mut tx = g.f.pool.begin().await.unwrap();
    let preview = backup_records::prune_preview(&mut tx, selection)
        .await
        .unwrap();
    assert_eq!(preview["prune_count"], 1);
    let digest = serde_json::from_value(preview["preview_sha256"].clone()).unwrap();
    let admitted = backup_records::admit_prune(&mut tx, selection, digest)
        .await
        .unwrap();
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].backup_id, id);
    tx.commit().await.unwrap();
    admitted.into_iter().next().unwrap().intent
}

async fn assert_retirement_replays(
    g: &Gear,
    generation: Uuid,
    intent: &serde_json::Value,
    directory: &std::path::Path,
) {
    let retired = g.capture.retire(generation, intent).await.unwrap();
    let replay = g.capture.retire(generation, intent).await.unwrap();
    assert!(!directory.exists());
    let mut tx = g.f.pool.begin().await.unwrap();
    api::finish_prune(&mut tx, retired).await.unwrap();
    api::finish_prune(&mut tx, replay).await.unwrap();
    tx.commit().await.unwrap();
    let id = generation.to_string();
    let state: String =
        sqlx::query_scalar("SELECT state FROM checklist.backup_generations WHERE id=$1")
            .bind(id)
            .fetch_one(&g.f.pool)
            .await
            .unwrap();
    assert_eq!(state, "retired");
}
