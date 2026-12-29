use super::*;
use checklist_store_media_inspection::project_icon_decoded_bytes;
use std::{sync::Arc, time::Duration};
use tokio::{
    runtime::Builder,
    sync::{Semaphore, oneshot},
};

const JPEG: &[u8] =
    include_bytes!("../../../../../checklist-store-media-inspection/fixtures/icon-gray.jpg");
const LOSSLESS: &[u8] = include_bytes!(
    "../../../../../checklist-store-media-inspection/fixtures/icon-lossless-2048-rgb.webp"
);

#[tokio::test]
async fn icon_parallel_max_lossless_commits_share_conversion_budget() {
    let capacity = 48 * 1024 * 1024;
    let budget = Arc::new(Semaphore::new(capacity));
    let reserve = |bytes| budget.clone().try_acquire_many_owned(bytes as u32).ok();
    let first_icon = PreparedProjectIcon::prepare(LOSSLESS.into()).unwrap();
    let second_icon = PreparedProjectIcon::prepare(LOSSLESS.into()).unwrap();
    let (first, second) = tokio::join!(
        decode_reserved(first_icon, reserve),
        decode_reserved(second_icon, reserve)
    );
    let thumbnail = match (first, second) {
        (Ok(result), Err(Error::Rule("OBJECT_WORK_BUSY")))
        | (Err(Error::Rule("OBJECT_WORK_BUSY")), Ok(result)) => result.unwrap(),
        _ => panic!("the arena must admit exactly one decode"),
    };
    assert!(!thumbnail.is_empty());
    assert_eq!(budget.available_permits(), capacity);
    assert!(decode(LOSSLESS.into(), reserve).await.unwrap().is_ok());
    assert_eq!(budget.available_permits(), capacity);
}

#[tokio::test]
async fn icon_decodes_only_after_reservation_and_releases_on_retry_and_failure() {
    let charge = project_icon_decoded_bytes(JPEG).unwrap();
    let budget = Arc::new(Semaphore::new(charge));
    let reserve = |bytes| debit(&budget, bytes, charge);
    let competing = reserve(charge).unwrap();
    assert!(matches!(
        decode(JPEG.into(), reserve).await,
        Err(Error::Rule("OBJECT_WORK_BUSY"))
    ));
    drop(competing);
    let thumbnail = decode(JPEG.into(), reserve).await.unwrap().unwrap();
    assert!(!thumbnail.is_empty());
    // Decode permit is released immediately after raster normalization, before DB/S3 I/O.
    assert_eq!(budget.available_permits(), charge);
    let mut invalid_raster = JPEG.to_vec();
    let sof = JPEG
        .windows(2)
        .position(|marker| marker == [0xff, 0xc0])
        .unwrap();
    invalid_raster[sof + 4] = 16; // The container is valid; the decoder rejects this sample precision.
    assert_eq!(project_icon_decoded_bytes(&invalid_raster), Ok(charge));
    assert!(matches!(
        decode(invalid_raster, reserve).await.unwrap(),
        Err(IconError::Malformed)
    ));
    assert_eq!(budget.available_permits(), charge);
    assert!(matches!(
        decode(vec![], |_| panic!("invalid header must not debit"))
            .await
            .unwrap(),
        Err(IconError::Unsupported)
    ));
}

#[test]
fn icon_canceled_request_keeps_reservation_until_blocking_task_finishes() {
    let runtime = Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(check_canceled_decode());
}

fn debit(budget: &Arc<Semaphore>, bytes: usize, charge: usize) -> Option<OwnedSemaphorePermit> {
    assert_eq!(bytes, charge);
    budget.clone().try_acquire_many_owned(bytes as u32).ok()
}

async fn check_canceled_decode() {
    let charge = project_icon_decoded_bytes(JPEG).unwrap();
    let budget = Arc::new(Semaphore::new(charge));
    let (unblock, wait) = oneshot::channel::<()>();
    let occupant = tokio::task::spawn_blocking(move || wait.blocking_recv().unwrap());
    let reserve = |bytes| debit(&budget, bytes, charge);
    let icon = PreparedProjectIcon::prepare(JPEG.into()).unwrap();
    let decode_request = decode_reserved(icon, reserve);
    let mut commit = Box::pin(decode_request);
    assert!(futures_util::poll!(commit.as_mut()).is_pending());
    drop(commit);
    assert_eq!(budget.available_permits(), 0);
    unblock.send(()).unwrap();
    occupant.await.unwrap();
    let released = tokio::time::timeout(Duration::from_secs(3), budget.acquire_many(charge as u32))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(released.num_permits(), charge);
}
