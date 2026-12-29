use super::batch_tests::write_private;
use super::*;
use crate::backups::ExactStorage;

fn recovery_fixture() -> (PathBuf, ExactStorage) {
    let (path, _) = fixture();
    let key_file = path.join("age.key");
    write_private(
        &key_file,
        synthetic_identity().to_string().expose_secret().as_bytes(),
    );
    let recovery = ExactStorage::backup_root_with_identity(&path, &key_file).unwrap();
    (path, recovery)
}

fn sealed_target(recovery: &ExactStorage, id: Uuid, data: &[u8]) -> StoredObject {
    let proof = FileProof::of(data);
    let hex: String = proof.sha256.iter().map(|b| format!("{b:02x}")).collect();
    StoredObject {
        locator: recovery
            .locator(&format!("system/objects/{id}/{hex}"))
            .unwrap(),
        proof,
    }
}

fn legacy_locator(recovery: &ExactStorage, gen_id: Uuid, id: Uuid) -> Locator {
    recovery
        .locator(&format!("system/backups/{gen_id}/managed/{id}"))
        .unwrap()
}

fn clone_spec(recovery: &ExactStorage, gen_id: Uuid, seed: u8) -> (Locator, StoredObject, Vec<u8>) {
    let id = Uuid::new_v4();
    let body = vec![seed.wrapping_add(11); 8192];
    (
        legacy_locator(recovery, gen_id, id),
        sealed_target(recovery, id, &body),
        body,
    )
}

async fn wait_removed(path: &Path) {
    for _ in 0..50 {
        if !path.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn clone_backup_batch_rejects_invalid_inputs() {
    let (_path, recovery) = recovery_fixture();
    let effect: Arc<dyn Send + Sync> = Arc::new(());
    let empty = recovery.clone_backup_batch(&[], effect.clone()).await;
    assert!(empty.unwrap().is_empty());

    let over: Vec<_> = (0..=ExactStorage::MANAGED_COPY_BATCH)
        .map(|i| (sealed_target(&recovery, Uuid::new_v4(), &[i as u8]), None))
        .collect();
    let res = recovery.clone_backup_batch(&over, effect.clone()).await;
    assert!(matches!(res, Err(Error::Forbidden)));

    let dup = sealed_target(&recovery, Uuid::new_v4(), b"dup");
    let dup_batch = [(dup.clone(), None), (dup.clone(), None)];
    let res = recovery
        .clone_backup_batch(&dup_batch, effect.clone())
        .await;
    assert!(matches!(res, Err(Error::Forbidden)));

    let db_key = format!(
        "system/backups/{}/database/{}",
        Uuid::new_v4(),
        Uuid::new_v4()
    );
    let non_sealed = StoredObject {
        locator: recovery.locator(&db_key).unwrap(),
        proof: FileProof::of(b"db"),
    };
    let res = recovery
        .clone_backup_batch(&[(non_sealed, None)], effect.clone())
        .await;
    assert!(matches!(res, Err(Error::Forbidden)));

    let foreign_loc = Locator::new("other-bucket", dup.locator.key()).unwrap();
    let foreign_dst = StoredObject {
        locator: foreign_loc.clone(),
        proof: dup.proof,
    };
    let res = recovery
        .clone_backup_batch(&[(foreign_dst, None)], effect.clone())
        .await;
    assert!(matches!(res, Err(Error::Forbidden)));
    let res = recovery
        .clone_backup_batch(&[(dup, Some(foreign_loc))], effect)
        .await;
    assert!(matches!(res, Err(Error::Forbidden)));
}

#[tokio::test]
async fn clone_backup_batch_orders_outcomes_and_reuses_sealed() {
    let (_path, recovery) = recovery_fixture();
    let effect: Arc<dyn Send + Sync> = Arc::new(());
    let gen_id = Uuid::new_v4();
    let specs: Vec<_> = (0..5u8).map(|i| clone_spec(&recovery, gen_id, i)).collect();
    recovery
        .upload_bytes(&specs[2].0, &specs[2].2)
        .await
        .unwrap();
    recovery
        .upload_bytes(&specs[4].0, &specs[4].2)
        .await
        .unwrap();
    recovery
        .upload_bytes(&specs[3].1.locator, &specs[3].2)
        .await
        .unwrap();

    let mixed = vec![
        (specs[0].1.clone(), None),
        (specs[1].1.clone(), Some(specs[1].0.clone())),
        (specs[2].1.clone(), Some(specs[2].0.clone())),
        (specs[3].1.clone(), None),
        (specs[4].1.clone(), Some(specs[4].0.clone())),
    ];
    let outcomes = recovery
        .clone_backup_batch(&mixed, effect.clone())
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 5);
    assert_eq!(outcomes[0], CloneOutcome::NeedsEncrypt);
    assert_eq!(outcomes[1], CloneOutcome::NeedsEncrypt);
    assert!(matches!(
        outcomes[2],
        CloneOutcome::Reflinked | CloneOutcome::Copied
    ));
    assert_eq!(outcomes[3], CloneOutcome::Reused);
    assert!(matches!(
        outcomes[4],
        CloneOutcome::Reflinked | CloneOutcome::Copied
    ));
    for idx in [2usize, 3, 4] {
        recovery.verify(&specs[idx].1).await.unwrap();
    }

    let reused_only = vec![
        (specs[2].1.clone(), Some(specs[2].0.clone())),
        (specs[3].1.clone(), None),
        (specs[4].1.clone(), Some(specs[4].0.clone())),
    ];
    let reused = recovery
        .clone_backup_batch(&reused_only, effect)
        .await
        .unwrap();
    assert_eq!(reused, vec![CloneOutcome::Reused; 3]);
}

#[tokio::test]
async fn clone_backup_batch_refuses_corrupt_target_and_prior() {
    let (path, recovery) = recovery_fixture();
    let effect: Arc<dyn Send + Sync> = Arc::new(());
    let gen_id = Uuid::new_v4();

    let bad_dst = sealed_target(&recovery, Uuid::new_v4(), b"sealed-body");
    recovery
        .upload_bytes(&bad_dst.locator, b"sealed-body")
        .await
        .unwrap();
    let dst_path = path.join(bad_dst.locator.key());
    let mut corrupt = fs::read(&dst_path).await.unwrap();
    *corrupt.last_mut().unwrap() ^= 0xFF;
    fs::write(&dst_path, &corrupt).await.unwrap();
    let res = recovery
        .clone_backup_batch(&[(bad_dst, None)], effect.clone())
        .await;
    assert!(matches!(res, Err(Error::Unproved)));

    let bad_src_id = Uuid::new_v4();
    let src_loc = legacy_locator(&recovery, gen_id, bad_src_id);
    let dst_obj = sealed_target(&recovery, bad_src_id, b"prior-body");
    recovery
        .upload_bytes(&src_loc, b"prior-body")
        .await
        .unwrap();
    let src_path = path.join(src_loc.key());
    let mut bad_src = fs::read(&src_path).await.unwrap();
    bad_src[0] ^= 0xFF;
    fs::write(&src_path, &bad_src).await.unwrap();
    let res = recovery
        .clone_backup_batch(&[(dst_obj.clone(), Some(src_loc))], effect.clone())
        .await;
    assert!(matches!(res, Err(Error::Unproved)));
    assert!(recovery.absent(&dst_obj.locator).await.unwrap());
    let pending = path.join(dst_obj.locator.key()).with_extension("pending");
    wait_removed(&pending).await;
    assert!(!pending.exists());
}

#[tokio::test]
async fn clone_backup_batch_reflink_skips_full_payload_decrypt() {
    let (path, recovery) = recovery_fixture();
    let effect: Arc<dyn Send + Sync> = Arc::new(());
    let gen_id = Uuid::new_v4();
    let big_id = Uuid::new_v4();
    let big_body = vec![0x5Au8; 512 * 1024];
    let big_src = legacy_locator(&recovery, gen_id, big_id);
    let big_dst = sealed_target(&recovery, big_id, &big_body);
    recovery.upload_bytes(&big_src, &big_body).await.unwrap();
    let big_src_path = path.join(big_src.key());
    let mut flipped_tail = fs::read(&big_src_path).await.unwrap();
    *flipped_tail.last_mut().unwrap() ^= 0xFF;
    fs::write(&big_src_path, &flipped_tail).await.unwrap();
    let outcome = recovery
        .clone_backup_batch(&[(big_dst.clone(), Some(big_src))], effect)
        .await;
    match outcome {
        Ok(outcomes) => {
            assert_eq!(outcomes, vec![CloneOutcome::Reflinked]);
            assert!(matches!(
                recovery.verify(&big_dst).await,
                Err(Error::Unproved)
            ));
        }
        Err(Error::Unproved) => assert!(recovery.absent(&big_dst.locator).await.unwrap()),
        Err(other) => panic!("unexpected clone error: {other:?}"),
    }
}
