//! CL-844: an agent deletes a round whose files were opened, and the private worker moves the files
//! that no ticket keeps into the Trash. A lease that still runs keeps only its own file.

use super::*;
use crate::opened_round::{
    Lease as Read, Opened, Stored, end_lease, open_file, opened_round, use_file,
};
use crate::round_fixture::RoundFixture;
use crate::round_worker::{SLICE, delete, finish, services};
use checklist_api_registry::registry::private_backup::{BackupLanes, BackupWorker};
use checklist_object_operations::backend::Locator;
use std::path::Path;

const KEPT: &str = "round-files";

struct File {
    id: Uuid,
    live: Locator,
    lease: String,
}

pub(crate) async fn deleted_round_moves_its_files() {
    let h = RoundFixture::new().await;
    h.seed_type().await;
    let g = Gear::over(h.fixture.clone()).await;
    ticket(&g.f.pool, KEPT, 300).await;
    let round = opened_round(&h, "Files of a deleted round").await;
    let files = files(&g, &round).await;
    back_up(&g).await;
    delete_as_agent(&h, &round).await;

    clean_up(&g, &files).await;
    cleanup_has_ended(&g, &round, &files).await;
}

/// The file with the running lease is the first in the order of the cleanup. A ticket keeps the
/// fourth one, and another record names the last one.
async fn files(g: &Gear, round: &Opened) -> [File; 5] {
    let files = [
        file(g, round, 1, None, Read::Running).await,
        file(g, round, 2, None, Read::Ended).await,
        file(g, round, 3, None, Read::Closed).await,
        file(g, round, 4, Some(KEPT), Read::Ended).await,
        file(g, round, 5, None, Read::Ended).await,
    ];
    name_elsewhere(g, &files[4]).await;
    files
}

/// Another round's take names the file, and no active reference says so.
async fn name_elsewhere(g: &Gear, file: &File) {
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,details)
         VALUES('another-take',$1,1,'media_candidate',jsonb_build_object('object_id',$2::uuid))",
    )
    .bind(PROJECT)
    .bind(file.id)
    .execute(&g.f.pool)
    .await
    .unwrap();
}

async fn clean_up(g: &Gear, [running, ended, closed, ..]: &[File; 5]) {
    let mut worker = bytes_worker(g).await;
    turns(g, &mut worker).await;
    in_trash(g, ended).await;
    in_trash(g, closed).await;
    in_place(g, running, "pending").await;
    end_lease(&g.f.pool, &running.lease).await;
    turns(g, &mut worker).await;
    in_trash(g, running).await;
}

/// A verified backup of the five files, without which none may move.
async fn back_up(g: &Gear) {
    let backup = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (generation, lease, run) = backup_start(g, &backup).await;
    g.capture.begin(generation).await.unwrap();
    backup_finish(g, generation, &lease, &run, 5).await;
}

async fn delete_as_agent(h: &RoundFixture, round: &Opened) {
    let services = services(h, SLICE);
    let operation = delete(h, &services, &round.round).await;
    let done = finish(h, &services, operation).await;
    assert_eq!(done, ("succeeded".into(), None));
}

async fn cleanup_has_ended(g: &Gear, round: &Opened, files: &[File; 5]) {
    in_place(g, &files[3], "retained").await;
    in_place(g, &files[4], "retained").await;
    let job: (String, i64, i64) = sqlx::query_as(
        "SELECT state,item_count,processed_count FROM checklist.storage_jobs WHERE media_round_id=$1",
    )
    .bind(round.id())
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(job, ("completed".into(), 5, 5));
}

/// Store the bytes in Garage and use them in the round, opened once.
async fn file(g: &Gear, round: &Opened, n: u128, ticket: Option<&str>, lease: Read) -> File {
    let id = Uuid::from_u128(n);
    let folder = ticket.map_or("shared".into(), |id| format!("tickets/{id}"));
    let key = format!("projects/{PROJECT}/{folder}/media/{id}/v1/take");
    let live = g.managed.locator(&key).unwrap();
    let bytes = format!("take with a lease that is {lease:?} on {ticket:?}");
    let proof = g.managed.upload_bytes(&live, bytes.as_bytes()).await;
    let proof = proof.unwrap();
    let stored = Stored {
        id,
        bucket: live.bucket(),
        key: live.key(),
        size: proof.bytes as i64,
        sha256: proof.sha256.as_slice(),
    };
    use_file(&g.f.pool, round, ticket, &stored).await;
    let lease = open_file(&g.f.pool, id, &round.target, lease, None).await;
    File { id, live, lease }
}

async fn bytes_worker(g: &Gear) -> BackupWorker {
    let work = g.scratch.join("worker");
    let mut private = tokio::fs::DirBuilder::new();
    private.mode(0o700).create(&work).await.unwrap();
    let unused = Path::new("/nonexistent");
    backup_worker(g, unused.into(), unused, &work)
}

/// The file lies only in the Trash, and its entry in the cleanup says so.
async fn in_trash(g: &Gear, file: &File) {
    assert_eq!(state(g, file).await, ("trashed".into(), "moved".into()));
    assert!(g.managed.absent(&file.live).await.unwrap());
    assert!(!g.managed.absent(&trash(g, file).await).await.unwrap());
}

/// The file lies where it was, and its entry in the cleanup has the state `entry`.
async fn in_place(g: &Gear, file: &File, entry: &str) {
    assert_eq!(state(g, file).await, ("available".into(), entry.into()));
    assert!(!g.managed.absent(&file.live).await.unwrap());
}

/// Turns of the private worker with only its lane for files, enough for each file and its steps.
async fn turns(g: &Gear, worker: &mut BackupWorker) {
    let lanes = BackupLanes {
        bytes: true,
        ..BackupLanes::default()
    };
    for _ in 0..8 {
        sqlx::query(
            "UPDATE checklist.worker_jobs SET available_at=clock_timestamp() WHERE state='ready'",
        )
        .execute(&g.f.pool)
        .await
        .unwrap();
        worker.turn_lanes(&g.f.store, lanes).await.unwrap();
    }
}

/// The state of the file and of its entry in the cleanup.
async fn state(g: &Gear, file: &File) -> (String, String) {
    sqlx::query_as(
        "SELECT o.state,i.state FROM checklist.objects o
         JOIN checklist.storage_job_items i ON i.object_id=o.id AND i.section='files' WHERE o.id=$1",
    )
    .bind(file.id)
    .fetch_one(&g.f.pool)
    .await
    .unwrap()
}

async fn trash(g: &Gear, file: &File) -> Locator {
    let key: String = sqlx::query_scalar("SELECT trash_key FROM checklist.objects WHERE id=$1")
        .bind(file.id)
        .fetch_one(&g.f.pool)
        .await
        .unwrap();
    g.managed.locator(&key).unwrap()
}
