use super::*;
use age::secrecy::ExposeSecret;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::Stdio;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

fn private_directory(path: &Path) {
    std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn fixture() -> (PathBuf, String) {
    let path = std::env::temp_dir().join(format!("checklist-3i-c2c-{}", Uuid::new_v4()));
    private_directory(&path);
    let key = format!(
        "system/backups/{}/database/{}",
        Uuid::new_v4(),
        Uuid::new_v4()
    );
    (path, key)
}

fn bech32_polymod(values: impl IntoIterator<Item = u8>) -> u32 {
    const GEN: [u32; 5] = [
        0x3b6a_57b2,
        0x2650_8e6d,
        0x1ea1_19fa,
        0x3d42_33dd,
        0x2a14_62b3,
    ];
    values.into_iter().fold(1u32, |mut chk, v| {
        let top = chk >> 25;
        chk = ((chk & 0x01ff_ffff) << 5) ^ u32::from(v);
        for (i, &g) in GEN.iter().enumerate() {
            chk ^= g * u32::from((top >> i) & 1 != 0);
        }
        chk
    })
}

fn synthetic_identity() -> x25519::Identity {
    const CHARSET: &[u8; 32] = b"QPZRY9X8GF2TVDW0S3JN54KHCE6MUA7L";
    let hrp = ["age", "secret", "key", ""].join("-");
    let mut scalar = [0u8; 32];
    scalar[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    scalar[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    let mut data = Vec::with_capacity(58);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in scalar {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            data.push(((acc >> bits) & 31) as u8);
        }
    }
    if bits > 0 {
        data.push(((acc << (5 - bits)) & 31) as u8);
    }
    let polymod = bech32_polymod(
        hrp.bytes()
            .map(|b| b >> 5)
            .chain([0])
            .chain(hrp.bytes().map(|b| b & 31))
            .chain(data.iter().copied())
            .chain([0; 6]),
    ) ^ 1;
    let checksum = (0..6).map(|i| ((polymod >> (5 * (5 - i))) & 31) as u8);
    let mut encoded = format!("{}1", hrp.to_ascii_uppercase());
    for v in data.into_iter().chain(checksum) {
        encoded.push(CHARSET[usize::from(v)] as char);
    }
    encoded.parse().expect("ephemeral classic X25519 identity")
}

#[tokio::test]
async fn recovery_artifact_is_stock_age_ciphertext() {
    let (path, key) = fixture();
    let identity = synthetic_identity();
    let root = BackupRoot::new(open_private_directory(&path).unwrap(), identity.clone()).unwrap();
    let input = b"synthetic PostgreSQL backup contents".repeat(8192);
    let proof = FileProof::of(&input);
    root.write(&key, input.as_slice(), proof).await.unwrap();
    root.verify(&key, proof).await.unwrap();

    let file = path.join(&key);
    let ciphertext = fs::read(&file).await.unwrap();
    assert!(ciphertext.starts_with(b"age-encryption.org/v1\n"));
    assert!(!ciphertext.windows(35).any(|part| part == &input[..35]));
    let mut restored = Vec::new();
    root.read(&key)
        .await
        .unwrap()
        .read_to_end(&mut restored)
        .await
        .unwrap();
    assert_eq!(restored, input);

    let wrong_identity = synthetic_identity();
    let wrong = BackupRoot::new(open_private_directory(&path).unwrap(), wrong_identity).unwrap();
    assert!(matches!(
        wrong.verify(&key, proof).await,
        Err(Error::Unproved)
    ));
    stock_age_decrypts(&file, &identity, &input).await;
    let wrong_proof = FileProof::of(&vec![b'x'; input.len()]);
    assert!(matches!(
        root.verify(&key, wrong_proof).await,
        Err(Error::Unproved)
    ));

    let mut tampered = ciphertext;
    *tampered.last_mut().unwrap() ^= 1;
    fs::write(&file, &tampered).await.unwrap();
    assert!(matches!(
        root.verify(&key, proof).await,
        Err(Error::Unproved)
    ));
    fs::write(&file, &tampered[..tampered.len() - 64])
        .await
        .unwrap();
    assert!(matches!(
        root.verify(&key, proof).await,
        Err(Error::Unproved)
    ));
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
    let (path, key) = fixture();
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
    let key_file = path.join("synthetic-identity");
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&key_file)
        .unwrap()
        .write_all(synthetic_identity().to_string().expose_secret().as_bytes())
        .unwrap();
    let root = BackupRoot::from_fd(directory.into(), &key_file).unwrap();
    assert_ne!(
        unsafe { libc::fcntl(root.directory.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
        0
    );

    fs::rename(&root_path, &moved).await.unwrap();
    private_directory(&root_path);
    let input = b"synthetic managed object";
    root.write(&key, input.as_slice(), FileProof::of(input))
        .await
        .unwrap();
    assert!(moved.join(&key).is_file());
    assert!(!root_path.join("system").exists());
    let mut restored = Vec::new();
    root.read(&key)
        .await
        .unwrap()
        .read_to_end(&mut restored)
        .await
        .unwrap();
    assert_eq!(restored, input);
    root.remove_batch(&[key.as_str()]).await.unwrap();
    assert!(root.absent(&key).await.unwrap());
}

#[tokio::test]
async fn recovery_rejects_symlink_descendants_and_writes_exact_ready_marker() {
    let (path, key) = fixture();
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
        root.write(&key, &input[..], FileProof::of(input))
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
    let (path, key) = fixture();
    let root =
        BackupRoot::new(open_private_directory(&path).unwrap(), synthetic_identity()).unwrap();
    let input = b"synthetic backup artifact".repeat(8192);
    let expected = FileProof::of(&input);
    assert!(matches!(
        root.write(&key, &input[..input.len() - 1], expected).await,
        Err(Error::Unproved)
    ));
    let target = path.join(&key);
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
            &BackupKey::new(&key).unwrap().pending,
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

    root.write(&key, input.as_slice(), expected).await.unwrap();
    assert!(!pending.exists());
    root.verify(&key, expected).await.unwrap();
}

#[tokio::test]
async fn publish_encrypted_spool_verifies_and_rejects_tamper() {
    let (path, key) = fixture();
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
    root.publish_spool(&key, &spool, proof).await.unwrap();
    root.verify(&key, proof).await.unwrap();

    let bad_key = format!(
        "system/backups/{}/database/{}",
        Uuid::new_v4(),
        Uuid::new_v4()
    );
    let mut bytes = fs::read(&spool).await.unwrap();
    *bytes.last_mut().unwrap() ^= 0xFF;
    fs::write(&spool, &bytes).await.unwrap();
    assert!(matches!(
        root.publish_spool(&bad_key, &spool, proof).await,
        Err(Error::Unproved)
    ));
    assert!(root.absent(&bad_key).await.unwrap());
    fs::write(&spool, &data).await.unwrap();
    assert!(matches!(
        root.publish_spool(&bad_key, &spool, proof).await,
        Err(Error::Unproved)
    ));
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
    let (path, key) = fixture();
    let root =
        BackupRoot::new(open_private_directory(&path).unwrap(), synthetic_identity()).unwrap();
    let parsed = BackupKey::new(&key).unwrap();
    let parents = Arc::new(root.parents(&parsed, true).unwrap().unwrap());
    let pending_path = path.join(&key).with_extension("pending");
    let data = b"stage-me";
    let staged = root
        .stage_reader((parents, parsed, FileProof::of(data), None), &data[..])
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
