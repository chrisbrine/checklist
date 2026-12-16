//! CL-697 seal-object-delta against a real capture, Garage and the encrypted backup root.
use super::*;
use checklist_object_delta::{DeltaRequest, seal_object_delta};
use checklist_server::base::seal_object_delta_for_fixture;
use checklist_store_core::Identity;
use serde_json::Value;

const DELTA_TICKET: &str = "object-delta";

async fn delta(g: &Gear, base: Uuid, prior: Vec<(Uuid, [u8; 32])>) -> Result<Value, Error> {
    let request = DeltaRequest { base, prior };
    seal_object_delta(&g.f.pool, &g.managed, &g.recovery, &request).await
}

fn pinned(receipt: &Value) -> (Uuid, [u8; 32]) {
    let text = receipt["manifest"]["sha256"].as_str().unwrap();
    let mut digest = [0u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap();
    }
    (receipt["delta"].as_str().unwrap().parse().unwrap(), digest)
}

async fn sealed_plaintext(g: &Gear, key: &str) -> Vec<u8> {
    let locator = g.recovery.locator(key).unwrap();
    let mut plain = Vec::new();
    let mut file = g.recovery.open_backup_file(&locator).await.unwrap();
    file.read_to_end(&mut plain).await.unwrap();
    plain
}

async fn backup_dirs(g: &Gear) -> Vec<String> {
    let mut names = Vec::new();
    let mut dir = tokio::fs::read_dir(g.backup_root.join("system/backups"))
        .await
        .unwrap();
    while let Some(entry) = dir.next_entry().await.unwrap() {
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    names
}

pub(crate) async fn object_delta() {
    let g = Gear::new().await;
    ticket(&g.f.pool, DELTA_TICKET, 300).await;
    g.object(DELTA_TICKET, b"captured in the base generation")
        .await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (base, lease, run) = backup_start(&g, &service).await;
    g.capture.begin(base).await.unwrap();
    backup_finish(&g, base, &lease, &run, 1).await;
    let (d1, d2) = deltas_cover_exactly_what_is_new(&g, base).await;
    pinned_identity_refuses_mismatch_before_writing(&g, base, &d1, &d2).await;
    earlier_deltas_and_bases_must_be_exact(&g, base, &d1).await;
    mismatched_base_object_proofs_are_not_covered(&g, base, &d1, &d2).await;
    trashed_and_provider_version_rules(&g, base).await;
}

async fn deltas_cover_exactly_what_is_new(g: &Gear, base: Uuid) -> (Value, Value) {
    let empty = delta(g, base, vec![]).await.unwrap();
    assert_eq!(empty["objects"], 0, "the base covers every live object");
    let (first, _) = g.object(DELTA_TICKET, b"written after the base").await;
    let d1 = delta(g, base, vec![]).await.unwrap();
    assert_eq!(d1["objects"], 1);
    assert_eq!(d1["sealed"][0]["id"], first.to_string());
    assert_eq!(
        sealed_plaintext(g, d1["sealed"][0]["key"].as_str().unwrap()).await,
        b"written after the base"
    );
    let (second, _) = g.object(DELTA_TICKET, b"written inside the fence").await;
    let d2 = delta(g, base, vec![pinned(&d1)]).await.unwrap();
    assert_eq!(d2["objects"], 1, "D2 seals only what the base and D1 miss");
    assert_eq!(d2["sealed"][0]["id"], second.to_string());
    let both = delta(g, base, vec![pinned(&d1), pinned(&d2)])
        .await
        .unwrap();
    assert_eq!(both["objects"], 0);
    println!(
        "seal-object-delta: D1 {} s, D2 {} s",
        d1["seconds"], d2["seconds"]
    );
    (d1, d2)
}

async fn pinned_identity_refuses_mismatch_before_writing(
    g: &Gear,
    base: Uuid,
    d1: &Value,
    d2: &Value,
) {
    let real = g.f.store.identity();
    let request = DeltaRequest {
        base,
        prior: vec![pinned(d1), pinned(d2)],
    };
    let ok = seal_object_delta_for_fixture(&g.f.pool, real, &g.managed, &g.recovery, &request)
        .await
        .unwrap();
    assert_eq!(ok["objects"], 0);
    let before = backup_dirs(g).await;
    let uncovered_request = DeltaRequest {
        base,
        prior: vec![],
    };
    let bad_identities = [
        Identity {
            server_id: Uuid::new_v4(),
            incarnation: real.incarnation,
        },
        Identity {
            server_id: real.server_id,
            incarnation: Uuid::new_v4(),
        },
        Identity {
            server_id: Uuid::nil(),
            incarnation: real.incarnation,
        },
        Identity {
            server_id: real.server_id,
            incarnation: Uuid::nil(),
        },
    ];
    for wrong in bad_identities {
        assert!(
            seal_object_delta_for_fixture(
                &g.f.pool,
                wrong,
                &g.managed,
                &g.recovery,
                &uncovered_request,
            )
            .await
            .is_err(),
            "identity mismatch {wrong:?} must refuse"
        );
        assert_eq!(
            backup_dirs(g).await,
            before,
            "refused identity must write nothing to the backup root"
        );
    }
}

async fn earlier_deltas_and_bases_must_be_exact(g: &Gear, base: Uuid, d1: &Value) {
    let (d1_id, _) = pinned(d1);
    let altered = delta(g, base, vec![(d1_id, [0; 32])]).await;
    assert!(
        matches!(altered, Err(Error::Changed)),
        "a prior manifest at another digest"
    );
    assert!(
        matches!(delta(g, Uuid::new_v4(), vec![]).await, Err(Error::Missing)),
        "non-existent base generation"
    );
    let (manifest_object, manifest_sha256): (Uuid, Vec<u8>) = sqlx::query_as(
        "SELECT manifest_object, manifest_sha256::bytea
         FROM checklist.backup_generations WHERE id = $1",
    )
    .bind(base.to_string())
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    for (label, state, verified, proof_order, with_manifest) in [
        ("incomplete", "incomplete", false, None, false),
        ("complete unverified", "complete", false, None, true),
        ("missing cleanup_proof_order", "complete", true, None, true),
        (
            "missing manifest_object",
            "complete",
            true,
            Some(999_998),
            false,
        ),
        ("retiring verified", "retiring", true, Some(999_999), true),
    ] {
        let bad_base = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO checklist.backup_generations
                 (id, revision, state, created_at, completed_at, verified_at,
                  cleanup_proof_order, manifest_object, manifest_sha256)
             VALUES ($1, 1, $2, now(),
                     CASE WHEN $2 = 'incomplete' THEN NULL ELSE now() END,
                     CASE WHEN $3 THEN now() ELSE NULL END,
                     $4, $5, $6)",
        )
        .bind(bad_base.to_string())
        .bind(state)
        .bind(verified)
        .bind(proof_order)
        .bind(with_manifest.then_some(manifest_object))
        .bind(with_manifest.then_some(manifest_sha256.as_slice()))
        .execute(&g.f.pool)
        .await
        .unwrap();
        assert!(
            matches!(delta(g, bad_base, vec![]).await, Err(Error::Missing)),
            "{label} base generation must refuse"
        );
    }
}

async fn insert_backup_object(g: &Gear, base: Uuid, id: Uuid, size: i64, sha256: &[u8]) {
    sqlx::query(
        "INSERT INTO checklist.backup_objects
             (backup_id, object_id, sha256, size, locator, verified_at)
         VALUES ($1, $2, $3, $4, $5, now())",
    )
    .bind(base.to_string())
    .bind(id)
    .bind(sha256)
    .bind(size)
    .bind(format!("system/backups/{base}/managed/{id}"))
    .execute(&g.f.pool)
    .await
    .unwrap();
}

async fn mismatched_base_object_proofs_are_not_covered(
    g: &Gear,
    base: Uuid,
    d1: &Value,
    d2: &Value,
) {
    let sha_payload = b"live payload whose base backup_objects sha256 differs";
    let size_payload = b"live payload whose base backup_objects size differs";
    let (diff_sha, _) = g.object(DELTA_TICKET, sha_payload).await;
    let (diff_size, _) = g.object(DELTA_TICKET, size_payload).await;
    let (sha_size, sha_bytes): (i64, Vec<u8>) =
        sqlx::query_as("SELECT size::bigint, sha256::bytea FROM checklist.objects WHERE id = $1")
            .bind(diff_sha)
            .fetch_one(&g.f.pool)
            .await
            .unwrap();
    let (size_size, size_bytes): (i64, Vec<u8>) =
        sqlx::query_as("SELECT size::bigint, sha256::bytea FROM checklist.objects WHERE id = $1")
            .bind(diff_size)
            .fetch_one(&g.f.pool)
            .await
            .unwrap();
    let mut wrong_sha = sha_bytes;
    wrong_sha[0] ^= 0xff;
    insert_backup_object(g, base, diff_sha, sha_size, &wrong_sha).await;
    insert_backup_object(g, base, diff_size, size_size + 1, &size_bytes).await;

    let sealed = delta(g, base, vec![pinned(d1), pinned(d2)]).await.unwrap();
    assert_eq!(sealed["objects"], 2);
    let rows = sealed["sealed"].as_array().unwrap();
    let mut by_id: std::collections::HashMap<String, &str> = std::collections::HashMap::new();
    for row in rows {
        by_id.insert(
            row["id"].as_str().unwrap().to_owned(),
            row["key"].as_str().unwrap(),
        );
    }
    assert_eq!(
        sealed_plaintext(g, by_id[&diff_sha.to_string()]).await,
        sha_payload
    );
    assert_eq!(
        sealed_plaintext(g, by_id[&diff_size.to_string()]).await,
        size_payload
    );
}

async fn trashed_and_provider_version_rules(g: &Gear, base: Uuid) {
    let payload = b"trashed managed payload";
    let (trashed_id, live_locator) = g.object(DELTA_TICKET, payload).await;
    let trash_locator = g
        .managed
        .locator(&format!("projects/{PROJECT}/trash/{trashed_id}"))
        .unwrap();
    g.managed
        .upload_bytes(&trash_locator, payload)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE checklist.objects
         SET state = 'trashed', trash_key = $2,
             trashed_at = now(), trash_expires_at = now() + interval '720 hours'
         WHERE id = $1",
    )
    .bind(trashed_id)
    .bind(trash_locator.key())
    .execute(&g.f.pool)
    .await
    .unwrap();
    let ok = delta(g, base, vec![]).await.unwrap();
    let trashed_row = ok["sealed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == trashed_id.to_string())
        .expect("trashed object should be sealed from trash_key");
    assert_eq!(
        sealed_plaintext(g, trashed_row["key"].as_str().unwrap()).await,
        payload
    );
    provider_versions_must_refuse(g, base, trashed_id, live_locator.key()).await;
}

async fn provider_versions_must_refuse(g: &Gear, base: Uuid, id: Uuid, live_key: &str) {
    sqlx::query("UPDATE checklist.objects SET trash_provider_version = 'v-trash' WHERE id = $1")
        .bind(id)
        .execute(&g.f.pool)
        .await
        .unwrap();
    assert!(
        matches!(delta(g, base, vec![]).await, Err(Error::Unproved)),
        "non-null trash_provider_version must refuse"
    );
    sqlx::query(
        "UPDATE checklist.objects
         SET state = 'available', trash_key = NULL, trashed_at = NULL,
             trash_expires_at = NULL, trash_provider_version = NULL,
             provider_version = 'v-live'
         WHERE id = $1 AND object_key = $2",
    )
    .bind(id)
    .bind(live_key)
    .execute(&g.f.pool)
    .await
    .unwrap();
    assert!(
        matches!(delta(g, base, vec![]).await, Err(Error::Unproved)),
        "non-null provider_version must refuse"
    );
}
