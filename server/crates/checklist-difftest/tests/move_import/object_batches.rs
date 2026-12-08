//! Object copies run in batches of 512 with 16 copies at a time. A failed copy
//! lets its started siblings finish. A resumed small copy needs no new charge,
//! and a resumed multipart copy is charged again, even after a refused charge.

use crate::fixture::{Services, Synthetic, Target};
use checklist_store_records::importer::Error;
use std::{fs, path::PathBuf};

/// The fixture's managed objects: the base attachment and 523 more.
const OBJECTS: i64 = 524;
const PENDING: &str = "SELECT count(*) FROM checklist.move_import_objects
    WHERE upload_id='checklist:multipart-initiation-pending'";
const ROWS: &str = "SELECT count(*) FROM checklist.move_import_objects";
const VERIFIED: &str =
    "SELECT count(*) FROM checklist.move_import_objects WHERE verified AND upload_id IS NULL";
const RESERVED: &str = "SELECT reserved_bytes FROM checklist.move_import";
const ATTACHMENTS: &str = "SELECT count(*) FROM checklist.object_references
    WHERE ref_kind='attachment' AND representation='original'";

#[tokio::test]
async fn failed_copy_in_a_parallel_batch_resumes_without_a_stale_upload() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "many-objects");
    let clean = services.target().await;
    clean.open(&source).stage().await.unwrap();
    let file = first_small_object(&source);
    let original = fs::read(&file).unwrap();
    let mut corrupt = original.clone();
    corrupt[0] ^= 1;
    fs::write(&file, &corrupt).unwrap();

    let target = services.target().await;
    let failed = target.open(&source).stage().await;
    assert!(matches!(failed, Err(Error::Conflict(_))), "{failed:?}");
    assert_eq!(target.scalar::<i64>(PENDING).await, 0);
    assert_eq!(
        target.scalar::<i64>(ROWS).await,
        512,
        "staging copies managed objects in bundle path order, so the first small \
         path must fall in the first batch of 512 and leave 512 journal rows"
    );
    assert_eq!(target.scalar::<i64>(VERIFIED).await, 0);

    fs::write(&file, &original).unwrap();
    target.open(&source).stage().await.unwrap();
    assert_eq!(target.scalar::<i64>(PENDING).await, 0);
    assert_eq!(target.scalar::<i64>(VERIFIED).await, OBJECTS);
    let charged = clean.scalar::<i64>(RESERVED).await;
    assert_eq!(target.scalar::<i64>(RESERVED).await, charged);

    target.open(&source).project().await.unwrap();
    assert_eq!(target.scalar::<i64>(ATTACHMENTS).await, OBJECTS);
    assert_eq!(target.scalar::<i64>(PENDING).await, 0);
    source.verify_source_unchanged();
}

#[tokio::test]
async fn failed_multipart_copy_is_charged_again_after_a_refused_charge() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::projection(&services, "many-objects");
    let file = managed_objects(&source, |bytes| bytes > 1024 * 1024).remove(0);
    let original = fs::read(&file).unwrap();
    fs::write(&file, vec![b'A'; original.len()]).unwrap();
    let digest = file.file_name().unwrap().to_str().unwrap();
    let upload = format!(
        "SELECT upload_id IS NOT NULL AND upload_id<>'checklist:multipart-initiation-pending'
         FROM checklist.move_import_objects WHERE digest=decode('{digest}','hex')"
    );

    let target = services.target().await;
    let failed = target.open(&source).stage().await;
    assert!(matches!(failed, Err(Error::Conflict(_))), "{failed:?}");
    assert_eq!(target.scalar::<i64>(PENDING).await, 0);
    assert!(target.scalar::<bool>(&upload).await);
    fs::write(&file, &original).unwrap();
    let charged = target.scalar::<i64>(RESERVED).await;
    set_reserved(&target, None).await;
    for _ in 0..2 {
        let refused = target.open(&source).stage().await;
        assert!(matches!(refused, Err(Error::StagingBudget)), "{refused:?}");
        assert!(target.scalar::<bool>(&upload).await);
    }

    set_reserved(&target, Some(charged)).await;
    target.open(&source).stage().await.unwrap();
    assert!(!target.scalar::<bool>(&upload).await);
    assert_eq!(target.scalar::<i64>(VERIFIED).await, OBJECTS);
    let recharge = target.scalar::<i64>(RESERVED).await - charged;
    assert!(recharge >= original.len() as i64, "recharge {recharge}");
    source.verify_source_unchanged();
}

/// Set the account, or bring it to one byte below the limit when `value` is
/// `None`, as other charges would.
async fn set_reserved(target: &Target, value: Option<i64>) {
    sqlx::query("UPDATE checklist.move_import SET reserved_bytes=coalesce($1,staging_budget-1)")
        .bind(value)
        .execute(&target.pool)
        .await
        .unwrap();
}

/// The first small object in name order, so the first batch holds it.
fn first_small_object(source: &Synthetic) -> PathBuf {
    managed_objects(source, |bytes| bytes < 1024).remove(0)
}

/// The managed files whose length passes `keep`, in name order.
fn managed_objects(source: &Synthetic, keep: impl Fn(u64) -> bool) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(source.bundle.join("managed"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| keep(fs::metadata(path).unwrap().len()))
        .collect();
    files.sort();
    files
}
