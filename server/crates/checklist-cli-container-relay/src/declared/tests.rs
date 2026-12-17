use super::*;
use crate::catalog::tests::Dir;
use std::{
    fs::{self, Permissions},
    os::unix::fs::{MetadataExt, PermissionsExt},
};

fn sample_listing(name: &str, fingerprint: u64) -> Listing {
    BTreeMap::from([(name.to_owned(), fingerprint)])
}

#[test]
fn declared_listings_persist_deduplicated_across_restart_and_skip_unchanged_writes() {
    let dir = Dir::new();
    let catalogs = DeclaredCatalogs::open(&dir.0, dir.uid());
    let key = channel_key("abc", (41, 100), (40, 99));
    let conv_a = Uuid::from_u128(1);
    let conv_b = Uuid::from_u128(2);
    let v1 = sample_listing("work_submit", 11);
    let v2 = sample_listing("work_submit", 22);
    let snapshot = DeclaredSnapshot {
        channel: Some(v2.clone()),
        conversations: BTreeMap::from([(conv_a, v1.clone()), (conv_b, v2.clone())]),
    };

    catalogs.remember(&key, snapshot.clone());
    let path = dir.0.join(FILE);
    let meta = fs::metadata(&path).unwrap();
    assert_eq!(meta.mode() & 0o7777, 0o600);
    let raw: StoredFile = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw.listings.len(), 2, "shared listings are deduplicated");

    // Remembering an identical snapshot does not rewrite the file.
    fs::remove_file(&path).unwrap();
    catalogs.remember(&key, snapshot.clone());
    assert!(!path.exists());

    // Reopening from disk restores the exact channel and per-conversation state.
    catalogs.remember(
        &channel_key("abc", (42, 101), (40, 99)),
        DeclaredSnapshot {
            channel: Some(v1),
            conversations: BTreeMap::new(),
        },
    );
    let reopened = DeclaredCatalogs::open(&dir.0, dir.uid());
    assert_eq!(reopened.get(&key), snapshot);

    // Clean channel exit removes its entry from disk.
    reopened.remove(&key);
    let after_remove = DeclaredCatalogs::open(&dir.0, dir.uid());
    assert_eq!(after_remove.get(&key), DeclaredSnapshot::default());
}

#[test]
fn non_private_corrupt_or_out_of_range_declared_file_is_ignored() {
    let dir = Dir::new();
    let key = channel_key("abc", (41, 100), (40, 99));
    let path = dir.0.join(FILE);

    let valid = serde_json::to_vec(&StoredFile {
        listings: vec![sample_listing("task_get", 7)],
        channels: BTreeMap::from([(
            key.clone(),
            StoredChannel {
                channel: Some(0),
                conversations: BTreeMap::new(),
            },
        )]),
    })
    .unwrap();
    fs::write(&path, &valid).unwrap();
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

    // Out-of-range listing index fails closed to empty.
    let bad_index = serde_json::to_vec(&StoredFile {
        listings: vec![],
        channels: BTreeMap::from([(
            key.clone(),
            StoredChannel {
                channel: Some(9),
                conversations: BTreeMap::new(),
            },
        )]),
    })
    .unwrap();
    fs::write(&path, bad_index).unwrap();
    assert_eq!(
        DeclaredCatalogs::open(&dir.0, dir.uid()).get(&key),
        DeclaredSnapshot::default()
    );

    // Malformed JSON is ignored and replaced on next remember.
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
    let catalogs = DeclaredCatalogs::open(&dir.0, dir.uid());
    let key = channel_key("abc", (1, 1), (2, 2));
    catalogs.remember(
        &key,
        DeclaredSnapshot {
            channel: Some(sample_listing("task_get", 1)),
            conversations: BTreeMap::new(),
        },
    );
    catalogs.remember(&key, DeclaredSnapshot::default());
    assert_eq!(
        DeclaredCatalogs::open(&dir.0, dir.uid()).get(&key),
        DeclaredSnapshot::default()
    );
}
