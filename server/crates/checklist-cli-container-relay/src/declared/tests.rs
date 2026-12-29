use super::*;
use crate::catalog::tests::Dir;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

fn sample_listing(name: &str, fingerprint: u64) -> Listing {
    BTreeMap::from([(name.to_owned(), fingerprint)])
}
#[test]
fn declared_listings_persist_deduplicated_across_restart_and_skip_unchanged_writes() {
    let dir = Dir::new();
    let catalogs = DeclaredCatalogs::open(&dir.0, dir.uid());
    let key = channel_key("abc", (41, 100), (40, 99));
    let (v1, v2) = (
        sample_listing("work_submit", 11),
        sample_listing("work_submit", 22),
    );
    let convs = BTreeMap::from([
        (Uuid::from_u128(1), v1.clone()),
        (Uuid::from_u128(2), v2.clone()),
    ]);
    let snap = DeclaredSnapshot {
        channel: Some(v2),
        conversations: convs,
    };
    catalogs.remember(&key, snap.clone());
    let path = dir.0.join(FILE);
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
    let raw: StoredFile = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw.listings.len(), 2);
    fs::remove_file(&path).unwrap();
    catalogs.remember(&key, snap.clone());
    assert!(!path.exists());
    let other = DeclaredSnapshot {
        channel: Some(v1),
        conversations: BTreeMap::new(),
    };
    catalogs.remember(&channel_key("abc", (42, 101), (40, 99)), other);
    let reopened = DeclaredCatalogs::open(&dir.0, dir.uid());
    assert_eq!(reopened.get(&key), snap);
    reopened.remove(&key);
    assert_eq!(
        DeclaredCatalogs::open(&dir.0, dir.uid()).get(&key),
        DeclaredSnapshot::default()
    );
}
#[test]
fn non_private_corrupt_or_out_of_range_declared_file_is_ignored() {
    let dir = Dir::new();
    let (key, path) = (channel_key("abc", (41, 100), (40, 99)), dir.0.join(FILE));
    let mk_file = |listings, ch| {
        let rec = StoredChannel {
            channel: Some(ch),
            conversations: BTreeMap::new(),
        };
        serde_json::to_vec(&StoredFile {
            listings,
            channels: BTreeMap::from([(key.clone(), rec)]),
        })
        .unwrap()
    };
    fs::write(&path, mk_file(vec![sample_listing("task_get", 7)], 0)).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        DeclaredCatalogs::open(&dir.0, dir.uid()).get(&key),
        DeclaredSnapshot::default()
    );
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        DeclaredCatalogs::open(&dir.0, dir.uid()).get(&key).channel,
        Some(sample_listing("task_get", 7))
    );
    fs::write(&path, mk_file(vec![], 9)).unwrap();
    assert_eq!(
        DeclaredCatalogs::open(&dir.0, dir.uid()).get(&key),
        DeclaredSnapshot::default()
    );
    fs::write(&path, b"not json").unwrap();
    let catalogs = DeclaredCatalogs::open(&dir.0, dir.uid());
    assert_eq!(catalogs.get(&key), DeclaredSnapshot::default());
    let fresh = DeclaredSnapshot {
        channel: Some(sample_listing("task_get", 8)),
        conversations: BTreeMap::new(),
    };
    catalogs.remember(&key, fresh.clone());
    assert_eq!(DeclaredCatalogs::open(&dir.0, dir.uid()).get(&key), fresh);
}
#[test]
fn empty_snapshot_removes_entry_and_limits_channel_capacity() {
    let dir = Dir::new();
    let (catalogs, key) = (
        DeclaredCatalogs::open(&dir.0, dir.uid()),
        channel_key("abc", (1, 1), (2, 2)),
    );
    let snap = DeclaredSnapshot {
        channel: Some(sample_listing("task_get", 1)),
        conversations: BTreeMap::new(),
    };
    catalogs.remember(&key, snap);
    catalogs.remember(&key, DeclaredSnapshot::default());
    assert_eq!(
        DeclaredCatalogs::open(&dir.0, dir.uid()).get(&key),
        DeclaredSnapshot::default()
    );
}
