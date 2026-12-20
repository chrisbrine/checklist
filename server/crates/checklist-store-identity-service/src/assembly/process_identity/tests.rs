use super::*;
use std::{
    io::{Cursor, Error as IoError},
    sync::atomic::{AtomicUsize, Ordering},
};

#[test]
fn hash_reader_produces_exact_sha256_hex() {
    assert_eq!(
        hash_reader(Cursor::new(b"")).unwrap(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_ne!(
        hash_reader(Cursor::new(b"release-v1")).unwrap(),
        hash_reader(Cursor::new(b"release-v2")).unwrap()
    );
}

#[test]
fn proc_self_exe_primary_path_skips_current_exe_fallback() {
    let fallback_calls = AtomicUsize::new(0);
    let id = compute_process_identity_with(
        || Ok(Cursor::new(b"running-inode-bytes")),
        || {
            fallback_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Cursor::new(b"replaced-on-disk-bytes"))
        },
        || "2026-12-19T20:00:00Z".into(),
    );
    assert_eq!(fallback_calls.load(Ordering::SeqCst), 0);
    assert_eq!(id.executable_source, ExecutableSource::ProcSelfExe);
    assert_eq!(id.fallback_reason(), None);
    assert_eq!(
        id.executable_sha256.as_deref(),
        Some(
            hash_reader(Cursor::new(b"running-inode-bytes"))
                .unwrap()
                .as_str()
        )
    );
    assert_eq!(id.started_at, "2026-12-19T20:00:00Z");
}

#[test]
fn proc_self_exe_failure_falls_back_to_current_exe_with_recorded_reason() {
    let id = compute_process_identity_with(
        || Err::<Cursor<&[u8]>, _>(IoError::new(ErrorKind::NotFound, "no procfs")),
        || Ok(Cursor::new(b"fallback-binary")),
        || "2026-12-19T20:00:00Z".into(),
    );
    assert_eq!(
        id.executable_source,
        ExecutableSource::CurrentExeFallback {
            reason: "proc_self_exe_not_found"
        }
    );
    assert_eq!(id.fallback_reason(), Some("proc_self_exe_not_found"));
    assert_eq!(
        id.executable_sha256.as_deref(),
        Some(
            hash_reader(Cursor::new(b"fallback-binary"))
                .unwrap()
                .as_str()
        )
    );

    let denied = compute_process_identity_with(
        || Err::<Cursor<&[u8]>, _>(IoError::new(ErrorKind::PermissionDenied, "denied")),
        || Err::<Cursor<&[u8]>, _>(IoError::new(ErrorKind::NotFound, "missing")),
        || "2026-12-19T20:00:00Z".into(),
    );
    assert_eq!(denied.executable_sha256, None);
    assert_eq!(
        denied.executable_source,
        ExecutableSource::Unavailable {
            reason: "proc_self_exe_permission_denied"
        }
    );
    assert_eq!(
        denied.fallback_reason(),
        Some("proc_self_exe_permission_denied")
    );
}

#[test]
fn cache_computes_once_at_init_and_reads_never_rehash() {
    let cache = ProcessIdentityCache::new();
    let hash_calls = AtomicUsize::new(0);
    assert!(cache.get().is_none());
    assert_eq!(hash_calls.load(Ordering::SeqCst), 0);

    let first = cache.init_with(|| {
        hash_calls.fetch_add(1, Ordering::SeqCst);
        compute_process_identity_with(
            || Ok(Cursor::new(b"release-v1")),
            || Err::<Cursor<&[u8]>, _>(IoError::new(ErrorKind::NotFound, "unused")),
            || "2026-12-19T20:00:00Z".into(),
        )
    });
    let second = cache.init_with(|| {
        hash_calls.fetch_add(1, Ordering::SeqCst);
        compute_process_identity_with(
            || Ok(Cursor::new(b"release-v2-replaced")),
            || Err::<Cursor<&[u8]>, _>(IoError::new(ErrorKind::NotFound, "unused")),
            || "2026-12-19T21:00:00Z".into(),
        )
    });
    assert_eq!(hash_calls.load(Ordering::SeqCst), 1);
    assert_eq!(first, second);
    assert_eq!(cache.get(), Some(first));
    assert_eq!(hash_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn init_process_identity_hashes_proc_self_exe_on_linux() {
    let first = init_process_identity();
    let second = cached_process_identity().expect("process identity must be cached");
    assert_eq!(first, second);
    let digest = first
        .executable_sha256
        .as_deref()
        .expect("executable_sha256");
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    );
    #[cfg(target_os = "linux")]
    {
        assert_eq!(first.executable_source, ExecutableSource::ProcSelfExe);
        assert_eq!(first.fallback_reason(), None);
        let direct = hash_reader(File::open(PROC_SELF_EXE).unwrap()).unwrap();
        assert_eq!(digest, direct);
    }
    let parsed = time::OffsetDateTime::parse(
        &first.started_at,
        &time::format_description::well_known::Rfc3339,
    )
    .expect("started_at must be valid RFC3339");
    assert!(parsed <= time::OffsetDateTime::now_utc());
}
