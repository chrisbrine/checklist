use super::*;
use crate::backups::ExactStorage;
use std::collections::HashMap;

async fn mock_s3(objects: HashMap<String, Vec<u8>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let objects = Arc::new(objects);
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve_mock(sock, objects.clone()));
        }
    });
    format!("http://{addr}")
}

async fn serve_mock(mut sock: tokio::net::TcpStream, objects: Arc<HashMap<String, Vec<u8>>>) {
    let _ = sock.set_nodelay(true);
    let mut buf = [0u8; 4096];
    while let Ok(n) = sock.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let path = std::str::from_utf8(&buf[..n])
            .unwrap_or("")
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|p| p.split('?').next())
            .unwrap_or("");
        let (status, body) = match objects.get(path) {
            Some(data) => ("200 OK", data.as_slice()),
            None => (
                "404 Not Found",
                b"<Error><Code>NoSuchKey</Code></Error>".as_slice(),
            ),
        };
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: \"t\"\r\nConnection: keep-alive\r\n\r\n",
            body.len()
        );
        if sock.write_all(head.as_bytes()).await.is_err() || sock.write_all(body).await.is_err() {
            break;
        }
    }
}

pub(super) fn write_private(path: &Path, data: &[u8]) {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(data)
        .unwrap();
}

async fn batch_fixture(
    count: usize,
) -> (
    PathBuf,
    Uuid,
    ExactStorage,
    ExactStorage,
    Vec<(Vec<u8>, StoredObject, StoredObject)>,
) {
    let (path, _) = fixture();
    let key_file = path.join("age.key");
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&key_file)
        .unwrap()
        .write_all(synthetic_identity().to_string().expose_secret().as_bytes())
        .unwrap();
    let gen_id = Uuid::new_v4();
    let mut ids: Vec<Uuid> = (0..count).map(|_| Uuid::new_v4()).collect();
    ids.sort();
    let mut store = HashMap::new();
    let mut rows = Vec::new();
    for (i, id) in ids.into_iter().enumerate() {
        let len = if i % 4 == 0 { 320 * 1024 } else { 12 * 1024 };
        let data = vec![(i as u8).wrapping_add(3); len];
        store.insert(format!("/managed/projects/p/{id}"), data.clone());
        rows.push((id, data));
    }
    let origin = mock_s3(store).await;
    let managed = ExactStorage::connect(&origin, "us-east-1", "k", "s", None, "managed").unwrap();
    let recovery = ExactStorage::backup_root_with_identity(&path, &key_file).unwrap();
    let items = rows
        .into_iter()
        .map(|(id, data)| {
            let proof = FileProof::of(&data);
            let src = StoredObject {
                locator: managed.locator(&format!("projects/p/{id}")).unwrap(),
                proof,
            };
            let dst = StoredObject {
                locator: recovery
                    .locator(&format!("system/backups/{gen_id}/managed/{id}"))
                    .unwrap(),
                proof,
            };
            (data, src, dst)
        })
        .collect();
    (path, gen_id, managed, recovery, items)
}

async fn seed_batch(
    count: usize,
) -> (
    PathBuf,
    Uuid,
    ExactStorage,
    ExactStorage,
    Vec<(Vec<u8>, StoredObject, StoredObject)>,
    Vec<(StoredObject, StoredObject)>,
    Arc<dyn Send + Sync>,
) {
    let (path, gen_id, managed, recovery, items) = batch_fixture(count).await;
    let copies: Vec<_> = items
        .iter()
        .map(|(_, s, d)| (s.clone(), d.clone()))
        .collect();
    let effect: Arc<dyn Send + Sync> = Arc::new(());
    managed
        .copy_managed_backup_batch(&recovery, &copies, effect.clone())
        .await
        .unwrap();
    (path, gen_id, managed, recovery, items, copies, effect)
}

#[tokio::test]
async fn batch_managed_copy_streams_mixed_sizes_and_recovers() {
    let (path, _, managed, recovery, items, copies, effect) = seed_batch(10).await;
    for (data, _, dst) in &items {
        recovery.verify(dst).await.unwrap();
        let mut out = Vec::new();
        recovery
            .open_backup_file(&dst.locator)
            .await
            .unwrap()
            .read_to_end(&mut out)
            .await
            .unwrap();
        assert_eq!(&out, data);
    }
    let target = path.join(copies[0].1.locator.key());
    fs::remove_file(&target).await.unwrap();
    write_private(&target.with_extension("pending"), b"stale");
    managed
        .copy_managed_backup_batch(&recovery, &copies, effect)
        .await
        .unwrap();
    assert!(!target.with_extension("pending").exists());
    recovery.verify(&copies[0].1).await.unwrap();
}

#[tokio::test]
async fn batch_missing_source_aborts_and_retire_batch_is_idempotent() {
    let (path, gen_id, managed, recovery, _, copies, effect) = seed_batch(4).await;
    let miss_id = Uuid::new_v4();
    let miss_proof = FileProof::of(b"missing");
    let miss = [(
        StoredObject {
            locator: managed.locator(&format!("projects/p/{miss_id}")).unwrap(),
            proof: miss_proof,
        },
        StoredObject {
            locator: recovery
                .locator(&format!("system/backups/{gen_id}/managed/{miss_id}"))
                .unwrap(),
            proof: miss_proof,
        },
    )];
    assert!(matches!(
        managed
            .copy_managed_backup_batch(&recovery, &miss, effect)
            .await,
        Err(Error::CaptureSourceMissing(id)) if id == miss_id
    ));
    assert!(!path.join(miss[0].1.locator.key()).exists());
    let locs: Vec<_> = copies.iter().map(|(_, dst)| dst.locator.clone()).collect();
    let stray = path.join(locs[0].key()).with_extension("pending");
    write_private(&stray, b"leftover");
    recovery.remove_backup_batch(&locs).await.unwrap();
    recovery.remove_backup_batch(&locs).await.unwrap();
    assert!(!stray.exists());
    for loc in &locs {
        assert!(recovery.absent(loc).await.unwrap());
    }
    let other_dir = recovery
        .locator(&format!(
            "system/backups/{gen_id}/database/{}",
            Uuid::new_v4()
        ))
        .unwrap();
    assert!(matches!(
        recovery
            .remove_backup_batch(&[locs[0].clone(), other_dir])
            .await,
        Err(Error::Forbidden)
    ));
}

#[tokio::test]
async fn publish_encrypted_spool_verifies_and_rejects_tamper() {
    let (path, locator) = fixture();
    let root =
        BackupRoot::new(open_private_directory(&path).unwrap(), synthetic_identity()).unwrap();
    let spool = path.join("dump.spool");
    let data = b"PGDMP".repeat(20_000);
    let proof = FileProof::of(&data);
    let mut f = File::from_std(
        OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&spool)
            .unwrap(),
    );
    {
        let mut w = root.spool_writer(&mut f).await.unwrap();
        w.write_all(&data).await.unwrap();
        w.shutdown().await.unwrap();
    }
    f.sync_all().await.unwrap();
    drop(f);
    root.publish_spool(&locator, &spool, proof).await.unwrap();
    root.verify(&StoredObject {
        locator: locator.clone(),
        proof,
    })
    .await
    .unwrap();
    let bad_loc = Locator::new(
        "checklist-recovery",
        &format!(
            "system/backups/{}/database/{}",
            Uuid::new_v4(),
            Uuid::new_v4()
        ),
    )
    .unwrap();
    let mut bytes = fs::read(&spool).await.unwrap();
    *bytes.last_mut().unwrap() ^= 0xFF;
    fs::write(&spool, &bytes).await.unwrap();
    assert!(matches!(
        root.publish_spool(&bad_loc, &spool, proof).await,
        Err(Error::Unproved)
    ));
    assert!(root.absent(&bad_loc).await.unwrap());
    fs::write(&spool, &data).await.unwrap();
    assert!(matches!(
        root.publish_spool(&bad_loc, &spool, proof).await,
        Err(Error::Unproved)
    ));
}
