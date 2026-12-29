use super::*;
use age::secrecy::ExposeSecret;
use std::{
    fs::OpenOptions,
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    process::Stdio,
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

fn private_directory(path: &Path) {
    std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn fixture() -> (PathBuf, Locator) {
    let path = std::env::temp_dir().join(format!("checklist-3i-c2c-{}", Uuid::new_v4()));
    private_directory(&path);
    let locator = Locator::new(
        "checklist-recovery",
        &format!(
            "system/backups/{}/database/{}",
            Uuid::new_v4(),
            Uuid::new_v4()
        ),
    )
    .unwrap();
    (path, locator)
}

fn synthetic_identity() -> x25519::Identity {
    // Public test vector for the scalar consisting of the bytes 0 through 31.
    "AGE-SECRET-KEY-1QQQSYQCYQ5RQWZQFPG9SCRGWPUGPZYSNZS23V9CCRYDPK8QARC0SWRYDWG"
        .parse()
        .expect("synthetic classic X25519 identity")
}

#[tokio::test]
async fn recovery_artifact_is_stock_age_ciphertext() {
    let (path, locator) = fixture();
    let identity = synthetic_identity();
    let root = BackupRoot::new(open_private_directory(&path).unwrap(), identity.clone()).unwrap();
    let input = b"synthetic PostgreSQL backup contents".repeat(8192);
    let object = StoredObject {
        locator: locator.clone(),
        proof: FileProof::of(&input),
    };
    root.write(&locator, input.as_slice(), object.proof)
        .await
        .unwrap();
    root.verify(&object).await.unwrap();

    let file = path.join(locator.key());
    let ciphertext = fs::read(&file).await.unwrap();
    assert!(ciphertext.starts_with(b"age-encryption.org/v1\n"));
    assert!(!ciphertext.windows(35).any(|part| part == &input[..35]));
    let mut restored = Vec::new();
    root.read(&locator)
        .await
        .unwrap()
        .read_to_end(&mut restored)
        .await
        .unwrap();
    assert_eq!(restored, input);

    // A distinct public vector for the scalar consisting of bytes 32 through 63.
    let wrong_identity =
        "AGE-SECRET-KEY-1YQSJYGEYY5NZW2PF9G4JCTFW9UCRZV3NXS6NVDEC8YARK0PA8CLSWXGG7Q"
            .parse()
            .expect("distinct synthetic classic X25519 identity");
    let wrong = BackupRoot::new(open_private_directory(&path).unwrap(), wrong_identity).unwrap();
    assert!(matches!(wrong.verify(&object).await, Err(Error::Unproved)));
    stock_age_decrypts(&file, &identity, &input).await;
    let wrong_proof = StoredObject {
        locator,
        proof: FileProof::of(&vec![b'x'; input.len()]),
    };
    assert!(matches!(
        root.verify(&wrong_proof).await,
        Err(Error::Unproved)
    ));

    let mut tampered = ciphertext;
    *tampered.last_mut().unwrap() ^= 1;
    fs::write(&file, &tampered).await.unwrap();
    assert!(matches!(root.verify(&object).await, Err(Error::Unproved)));
    fs::write(&file, &tampered[..tampered.len() - 64])
        .await
        .unwrap();
    assert!(matches!(root.verify(&object).await, Err(Error::Unproved)));
}

async fn stock_age_decrypts(file: &Path, identity: &x25519::Identity, expected: &[u8]) {
    let launched = Command::new("age")
        .args(["-d", "-i", "-"])
        .arg(file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let mut age = match launched {
        Ok(age) => age,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            eprintln!("stock age unavailable");
            return;
        }
        Err(error) => panic!("stock age failed to start: {error}"),
    };
    let mut stdin = age.stdin.take().unwrap();
    stdin
        .write_all(identity.to_string().expose_secret().as_bytes())
        .await
        .unwrap();
    stdin.write_all(b"\n").await.unwrap();
    drop(stdin);
    let decrypted =
        tokio::time::timeout(std::time::Duration::from_secs(10), age.wait_with_output())
            .await
            .unwrap()
            .unwrap();
    assert!(decrypted.status.success());
    assert_eq!(decrypted.stdout, expected);
}

#[tokio::test]
async fn recovery_stays_on_the_open_directory_after_path_replacement() {
    let (path, locator) = fixture();
    let root_path = path.join("original");
    let moved = path.join("moved");
    private_directory(&root_path);
    let directory = open_private_directory(&root_path).unwrap();
    let flags = unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_GETFD) };
    assert_eq!(
        unsafe {
            libc::fcntl(
                directory.as_raw_fd(),
                libc::F_SETFD,
                flags & !libc::FD_CLOEXEC,
            )
        },
        0
    );
    let key = path.join("synthetic-identity");
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&key)
        .unwrap()
        .write_all(synthetic_identity().to_string().expose_secret().as_bytes())
        .unwrap();
    let root = BackupRoot::from_fd(directory.into(), &key).unwrap();
    assert_ne!(
        unsafe { libc::fcntl(root.directory.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
        0
    );

    fs::rename(&root_path, &moved).await.unwrap();
    private_directory(&root_path);
    let input = b"synthetic managed object";
    root.write(&locator, input.as_slice(), FileProof::of(input))
        .await
        .unwrap();
    assert!(moved.join(locator.key()).is_file());
    assert!(!root_path.join("system").exists());
    let mut restored = Vec::new();
    root.read(&locator)
        .await
        .unwrap()
        .read_to_end(&mut restored)
        .await
        .unwrap();
    assert_eq!(restored, input);
    root.remove_batch(std::slice::from_ref(&locator))
        .await
        .unwrap();
    assert!(root.absent(&locator).await.unwrap());
}

#[tokio::test]
async fn recovery_rejects_symlink_descendants_and_writes_exact_ready_marker() {
    let (path, locator) = fixture();
    let root_path = path.join("root");
    let outside = path.join("outside");
    private_directory(&root_path);
    private_directory(&outside);
    std::os::unix::fs::symlink(&outside, root_path.join("system")).unwrap();
    let root = BackupRoot::new(
        open_private_directory(&root_path).unwrap(),
        synthetic_identity(),
    )
    .unwrap();
    let input = b"synthetic";
    assert!(
        root.write(&locator, &input[..], FileProof::of(input))
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    publish_ready(&outside).unwrap();
    assert_eq!(fs::read(outside.join("ready")).await.unwrap(), b"ready\n");
    assert!(!outside.join("ready.pending").exists());
}

#[tokio::test]
async fn recovery_retry_replaces_only_encrypted_staging() {
    let (path, locator) = fixture();
    let root =
        BackupRoot::new(open_private_directory(&path).unwrap(), synthetic_identity()).unwrap();
    let input = b"synthetic backup artifact".repeat(8192);
    let expected = FileProof::of(&input);
    assert!(matches!(
        root.write(&locator, &input[..input.len() - 1], expected)
            .await,
        Err(Error::Unproved)
    ));
    let target = path.join(locator.key());
    assert!(!target.exists());
    let pending = target.with_extension("pending");
    assert!(
        !pending.exists(),
        "an orderly failed copy retires its partial"
    );
    // Model a process stop, where destructors did not run.
    let mut interrupted = File::from_std(
        new_file_at(
            &open_private_directory(target.parent().unwrap()).unwrap(),
            &BackupKey::new(&locator).unwrap().pending,
        )
        .unwrap(),
    );
    {
        let mut stream = root.spool_writer(&mut interrupted).await.unwrap();
        stream.write_all(&input[..65_536]).await.unwrap();
        stream.flush().await.unwrap();
    }
    interrupted.sync_all().await.unwrap();
    let ciphertext = fs::read(&pending).await.unwrap();
    assert!(ciphertext.starts_with(b"age-encryption.org/v1\n"));
    assert!(!ciphertext.windows(24).any(|part| part == &input[..24]));

    root.write(&locator, input.as_slice(), expected)
        .await
        .unwrap();
    assert!(!pending.exists());
    root.verify(&StoredObject {
        locator,
        proof: expected,
    })
    .await
    .unwrap();
}

struct SmallChunkReader {
    data: Vec<u8>,
    pos: usize,
    step: usize,
}

impl tokio::io::AsyncRead for SmallChunkReader {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let rem = self.data.len() - self.pos;
        let take = rem.min(self.step).min(buf.remaining());
        buf.put_slice(&self.data[self.pos..self.pos + take]);
        self.pos += take;
        std::task::Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn pump_reader_recycles_fixed_buffers_across_many_small_chunks() {
    let payload: Vec<u8> = (0..(512 * 1024)).map(|i| (i % 251) as u8).collect();
    let reader = SmallChunkReader {
        data: payload.clone(),
        pos: 0,
        step: 512,
    };
    let (data_tx, mut data_rx) = tokio::sync::mpsc::channel(3);
    let (recycle_tx, recycle_rx) = tokio::sync::mpsc::channel(3);
    let mut initial_ptrs = std::collections::HashSet::new();
    for _ in 0..3 {
        let buf = vec![0u8; 64 * 1024];
        initial_ptrs.insert(buf.as_ptr() as usize);
        recycle_tx.try_send(buf).unwrap();
    }
    let producer = tokio::spawn(write::pump_reader(
        reader,
        data_tx,
        recycle_rx,
        payload.len() as u64,
    ));
    let mut received = Vec::with_capacity(payload.len());
    let mut seen_ptrs = std::collections::HashSet::new();
    let mut chunks = 0usize;
    while let Some((buf, len)) = data_rx.recv().await
        && len > 0
    {
        chunks += 1;
        seen_ptrs.insert(buf.as_ptr() as usize);
        received.extend_from_slice(&buf[..len]);
        let _ = recycle_tx.try_send(buf);
    }
    producer.await.unwrap().unwrap();
    assert_eq!(chunks, 1024);
    assert_eq!(received, payload);
    assert!(seen_ptrs.is_subset(&initial_ptrs));
}

#[tokio::test]
async fn pending_file_drop_without_pub_ctx_offloads_and_cleans_up() {
    let (path, locator) = fixture();
    let root =
        BackupRoot::new(open_private_directory(&path).unwrap(), synthetic_identity()).unwrap();
    let key = BackupKey::new(&locator).unwrap();
    let parents = Arc::new(root.parents(&key, true).unwrap().unwrap());
    let pending_path = path.join(locator.key()).with_extension("pending");
    let data = b"stage-me";
    let staged = root
        .stage_reader((parents, key, FileProof::of(data), None), &data[..])
        .await
        .unwrap();
    assert!(pending_path.exists());
    drop(staged);
    wait_until_removed(&pending_path).await;
    assert!(
        !pending_path.exists(),
        "dropping armed PendingFile without pub_ctx must remove .pending via spawn_blocking"
    );
}

async fn wait_until_removed(path: &std::path::Path) {
    for _ in 0..50 {
        if !path.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[path = "batch_tests.rs"]
mod batch_tests;
#[path = "clone_tests.rs"]
mod clone_tests;
