use super::{
    media_records::canceled_round, storage::private_worker_command, tickets::seed_project,
    upload::upload,
};
use crate::{
    assembly::{Assembly, send, sign},
    identity_fixture::PROJECT,
};
use checklist_object_operations::{
    backend::Locator,
    backups::{ExactStorage, FileProof, StoredObject},
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use sqlx::{PgPool, types::Json};
use std::{
    env, fs, io,
    net::SocketAddr,
    path::Path,
    process::Child,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};
use uuid::Uuid;

const ORIGINAL: &[u8] = b"round-owned original protected throughout restart";
const RETAINED: &[u8] = b"independently referenced media remains live";

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled media deletion, private recovery and Garage"
)]
async fn interrupted_round_trash_copy_reclaims_the_original_effect() {
    let (mut server, move_id, retained_id, round) = protected_round_fixture().await;
    let round_id = round["id"].as_str().unwrap();

    let InterruptedWorker {
        garage,
        relay,
        copy_reply,
        mut worker,
        recovery,
        mut interrupted,
        backup,
    } = start_interrupted_worker(&server, move_id).await;
    let backup_id = backup["backup_id"].as_str().unwrap();

    let method = "media_round_delete";
    let args = json!({"round_id":round_id,"expected_revision":round["revision"],
        "reason":"Remove the selected round and retire only its owned bytes."});
    let admission = server.mint(&server.db.owner).await;
    let envelope = server
        .owner_headers(method, Some(PROJECT), &args, &admission)
        .await;
    let delete = |server: &Assembly| {
        let owner = &server.db.owner;
        sign(
            server.command(method, Some(PROJECT), &args, owner, &admission),
            owner,
            &envelope,
            &server.db.owner_key,
        )
    };
    let deleted = admit_deletion(&server, delete(&server)).await;
    let operation = deleted["operation_id"].as_str().unwrap();
    let receipt = deleted["data"]["byte_deletion_receipt_id"]
        .as_str()
        .unwrap();

    let effect = held_copy(&server.db.pool, copy_reply, move_id, receipt).await;
    let managed = garage_storage(garage);
    // Garage has durable bytes, while the old worker has received no reply
    // and therefore has not admitted removal of the live object.
    managed.verify(&effect.trash).await.unwrap();
    managed.verify(&effect.live).await.unwrap();
    interrupted.stop();

    server.restart_http_in_place().await;
    let mut resumed = RecoveryProcess(worker.spawn().unwrap());
    verify_reclaimed_copy(&server.db.pool, &mut resumed, &effect, &relay, &managed).await;
    verify_reconciled_records(&server.db.pool, &effect, backup_id, receipt, admission.id).await;
    verify_retained_bytes(&server.db.pool, &managed, retained_id, receipt).await;
    verify_backup_bytes(&server.db.pool, &effect, backup_id, &recovery).await;

    let (status, replay) = server
        .terminal(&server.db.owner, Some(PROJECT), send(delete(&server)).await)
        .await;
    assert_eq!(status, StatusCode::OK, "{}", replay["error"]["code"]);
    assert_eq!(replay["operation_id"], operation);
    assert_eq!(replay["data"]["byte_deletion_receipt_id"], receipt);
}

struct InterruptedWorker {
    garage: SocketAddr,
    relay: CopyRelay,
    copy_reply: oneshot::Receiver<io::Result<()>>,
    worker: std::process::Command,
    recovery: std::path::PathBuf,
    interrupted: RecoveryProcess,
    backup: Value,
}

async fn start_interrupted_worker(server: &Assembly, move_id: Uuid) -> InterruptedWorker {
    let garage: SocketAddr = env::var("CHECKLIST_TEST_S3_ADDR").unwrap().parse().unwrap();
    assert!(garage.ip().is_loopback());
    let (relay, copy_reply) = CopyRelay::start(garage, move_id).await;
    let (mut worker, recovery) = private_worker_command(server, false).await;
    worker.env(
        "CHECKLIST_SERVER_S3_ENDPOINT",
        format!("http://{}", relay.listen),
    );
    let interrupted = RecoveryProcess(worker.spawn().unwrap());
    let backup = owner_data(
        server,
        None,
        "backup_create",
        json!({
            "reason":"Verify the synthetic round originals before cleanup."
        }),
    )
    .await;

    InterruptedWorker {
        garage,
        relay,
        copy_reply,
        worker,
        recovery,
        interrupted,
        backup,
    }
}

async fn admit_deletion(server: &Assembly, request: reqwest::RequestBuilder) -> Value {
    let response = send(request).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let (status, deleted) = server
        .terminal(&server.db.owner, Some(PROJECT), response)
        .await;
    assert_eq!(status, StatusCode::OK, "{}", deleted["error"]["code"]);
    deleted
}

async fn protected_round_fixture() -> (Assembly, Uuid, Uuid, Value) {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let move_id = upload_media(&server, "move-original.txt", ORIGINAL).await;
    let retained_id = upload_media(&server, "retained-original.txt", RETAINED).await;
    let round = seed_protected_round(&server, move_id, retained_id).await;
    (server, move_id, retained_id, round)
}

async fn seed_protected_round(server: &Assembly, move_id: Uuid, retained_id: Uuid) -> Value {
    let authoring: Value =
        serde_json::from_str(include_str!("../../fixtures/3Ga/scoped-authoring.json")).unwrap();
    let draft = authoring["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["id"] == "draft")
        .unwrap();
    let round = canceled_round(
        server,
        PROJECT,
        "Synthetic protected round copy",
        &draft["params"],
    )
    .await;
    let round_id = round["id"].as_str().unwrap();
    seed_round_references(&server.db.pool, round_id, move_id, retained_id).await;

    round
}

struct CopyEffect {
    move_id: Uuid,
    intent_id: Uuid,
    job_id: Uuid,
    epoch: i64,
    live: StoredObject,
    trash: StoredObject,
}

async fn held_copy(
    pool: &PgPool,
    copy_reply: oneshot::Receiver<io::Result<()>>,
    move_id: Uuid,
    receipt: &str,
) -> CopyEffect {
    timeout(Duration::from_secs(15), copy_reply)
        .await
        .expect("private worker dispatched the exact CopyObject")
        .expect("Garage answered the blocked CopyObject")
        .expect("Garage accepted the protected copy");
    let (intent_id, job_id, epoch, live, trash): (Uuid, Uuid, i64, Json<Locator>, Json<Locator>) =
        sqlx::query_as(
            "SELECT i.id,w.id,w.lease_epoch,i.live_locator::jsonb,i.trash_locator::jsonb
             FROM checklist.object_removal_intents i JOIN checklist.worker_jobs w ON w.id=i.cleanup_worker_id
             JOIN checklist.objects o ON o.id=i.object_id
             WHERE i.object_id=$1 AND w.target_id=$2 AND w.kind='retention_bytes' AND w.state='leased'
               AND i.state='copying' AND i.admitted_at IS NULL AND o.state='available'",
        ).bind(move_id).bind(receipt).fetch_one(pool).await.unwrap();
    let proof = FileProof::of(ORIGINAL);
    CopyEffect {
        move_id,
        intent_id,
        job_id,
        epoch,
        live: StoredObject {
            locator: live.0,
            proof,
        },
        trash: StoredObject {
            locator: trash.0,
            proof,
        },
    }
}

async fn verify_reclaimed_copy(
    pool: &PgPool,
    resumed: &mut RecoveryProcess,
    effect: &CopyEffect,
    relay: &CopyRelay,
    managed: &ExactStorage,
) {
    let (state, new_epoch, attempts): (String, i64, i32) = timeout(
        Duration::from_secs(65),
        wait_for_reclaimed_copy(pool, resumed, effect.job_id),
    )
    .await
    .expect("replacement worker reclaims the original lease after its real expiry");
    assert_eq!(state, "complete");
    assert!(new_epoch > effect.epoch);
    assert_eq!(attempts, 2, "one initial claim and one reclaimed lease");
    assert_eq!(
        relay.copies.load(Ordering::Relaxed),
        1,
        "resume verifies the existing copy"
    );
    assert!(managed.absent(&effect.live.locator).await.unwrap());
    managed.verify(&effect.trash).await.unwrap();
}

async fn wait_for_reclaimed_copy(
    pool: &PgPool,
    resumed: &mut RecoveryProcess,
    job_id: Uuid,
) -> (String, i64, i32) {
    loop {
        assert!(
            resumed.0.try_wait().unwrap().is_none(),
            "replacement worker must stay running"
        );
        let row: (String, i64, i32) = sqlx::query_as(
            "SELECT state,lease_epoch,attempt_count FROM checklist.worker_jobs WHERE id=$1",
        )
        .bind(job_id)
        .fetch_one(pool)
        .await
        .unwrap();
        if matches!(row.0.as_str(), "complete" | "failed" | "suspended") {
            return row;
        }
        sleep(Duration::from_millis(250)).await;
    }
}

async fn verify_reconciled_records(
    pool: &PgPool,
    effect: &CopyEffect,
    backup_id: &str,
    receipt: &str,
    command_id: Uuid,
) {
    let intents: Vec<(Uuid, String, Option<String>, Json<Locator>)> = sqlx::query_as(
        "SELECT id,state,backup_id::text,trash_locator::jsonb FROM checklist.object_removal_intents WHERE object_id=$1",
    ).bind(effect.move_id).fetch_all(pool).await.unwrap();
    assert_eq!(intents.len(), 1, "one durable intent for the exact source");
    let (id, intent_state, generation, destination) = &intents[0];
    assert_eq!(*id, effect.intent_id);
    assert_eq!(intent_state, "reconciled");
    assert_eq!(generation.as_deref(), Some(backup_id));
    assert!(destination.0 == effect.trash.locator);
    let pins: (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(released_at) FROM checklist.backup_object_pins
         WHERE backup_id=$1 AND object_id=$2 AND cleanup_job_id=$3",
    )
    .bind(backup_id)
    .bind(effect.move_id)
    .bind(effect.job_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(pins, (1, 1), "one backup pin was held until reconciliation");
    let (state, copies) : (String, i64) = sqlx::query_as(
        "SELECT j.state,count(*) FILTER (WHERE i.state='moved' AND i.object_id=$2)
         FROM checklist.storage_jobs j JOIN checklist.storage_job_items i ON i.job_id=j.id AND i.section='files'
         WHERE j.id=$1 AND j.parent_command_id=$3 GROUP BY j.state",
    ).bind(receipt).bind(effect.move_id).bind(command_id.to_string())
        .fetch_one(pool).await.unwrap();
    assert_eq!((state.as_str(), copies), ("completed", 1));
}

async fn verify_retained_bytes(
    pool: &PgPool,
    managed: &ExactStorage,
    retained_id: Uuid,
    receipt: &str,
) {
    let retained_live: String = sqlx::query_scalar(
        "SELECT o.object_key FROM checklist.objects o JOIN checklist.storage_job_items i ON i.object_id=o.id
         JOIN checklist.object_references r ON r.object_id=o.id AND r.ref_kind='object_series' AND r.active
         WHERE o.id=$1 AND o.state='available' AND i.job_id=$2 AND i.section='files'
           AND i.state='retained' AND i.reason='shared_reference'
           AND NOT EXISTS(SELECT FROM checklist.object_removal_intents WHERE object_id=o.id)",
    ).bind(retained_id).bind(receipt).fetch_one(pool).await.unwrap();
    managed
        .verify(&StoredObject {
            locator: managed.locator(&retained_live).unwrap(),
            proof: FileProof::of(RETAINED),
        })
        .await
        .unwrap();
}

async fn verify_backup_bytes(pool: &PgPool, effect: &CopyEffect, backup_id: &str, recovery: &Path) {
    let backup_key: String = sqlx::query_scalar(
        "SELECT locator FROM checklist.backup_objects WHERE backup_id=$1 AND object_id=$2",
    )
    .bind(backup_id)
    .bind(effect.move_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let backup_store = ExactStorage::backup_root_with_identity(
        recovery,
        &recovery.parent().unwrap().join("age-fixture"),
    )
    .unwrap();
    backup_store
        .verify(&StoredObject {
            locator: backup_store.locator(&backup_key).unwrap(),
            proof: effect.trash.proof,
        })
        .await
        .unwrap();
}

async fn upload_media(server: &Assembly, name: &str, bytes: &[u8]) -> Uuid {
    serde_json::from_value(upload(server, None, name, "media", bytes).await["object_id"].clone())
        .unwrap()
}

async fn owner_data(server: &Assembly, project: Option<&str>, method: &str, args: Value) -> Value {
    let reply = server.owner_command(method, project, &args).await;
    let (status, receipt) = server.terminal(&server.db.owner, project, reply).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{method}: {}",
        receipt["error"]["code"]
    );
    receipt["data"].clone()
}

async fn seed_round_references(pool: &PgPool, round: &str, moved: Uuid, retained: Uuid) {
    let mut db = pool.begin().await.unwrap();
    // Model an imported candidate that owns the original on its own. The
    // other candidate has a separate, still-live uploaded-object reference.
    assert_eq!(sqlx::query(
        "UPDATE checklist.object_references SET active=false WHERE object_id=$1 AND ref_kind='object_series' AND active",
    ).bind(moved).execute(&mut *db).await.unwrap().rows_affected(), 1);
    for (object, candidate) in [
        (moved, "owned-trash-candidate"),
        (retained, "shared-trash-candidate"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
             VALUES($1,$2,1,'media_candidate',$3,'{}')",
        )
        .bind(candidate)
        .bind(PROJECT)
        .bind(round)
        .execute(&mut *db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,active)
             VALUES($1,'media_candidate',$2,'original',$3,true)",
        ).bind(object).bind(candidate).bind(PROJECT).execute(&mut *db).await.unwrap();
    }
    db.commit().await.unwrap();
}

fn garage_storage(garage: SocketAddr) -> ExactStorage {
    let key = fs::read_to_string(env::var_os("CHECKLIST_3I_S3_ACCESS_FILE").unwrap()).unwrap();
    let secret = fs::read_to_string(env::var_os("CHECKLIST_3I_S3_SECRET_FILE").unwrap()).unwrap();
    ExactStorage::connect(
        &format!("http://{garage}"),
        "us-east-1",
        key.trim(),
        secret.trim(),
        None,
        "checklist-managed",
    )
    .unwrap()
}

struct RecoveryProcess(Child);

impl RecoveryProcess {
    fn stop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            self.0.kill().unwrap();
        }
        self.0.wait().unwrap();
    }
}

impl Drop for RecoveryProcess {
    fn drop(&mut self) {
        if self.0.try_wait().is_ok_and(|status| status.is_none()) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

struct CopyRelay {
    listen: SocketAddr,
    copies: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl CopyRelay {
    async fn start(garage: SocketAddr, object: Uuid) -> (Self, oneshot::Receiver<io::Result<()>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap();
        let (sighting, reply) = oneshot::channel();
        let counter = Arc::new(AtomicUsize::new(0));
        let copies = counter.clone();
        let target = format!("/{object}/");
        let task = tokio::spawn(relay_copies(listener, garage, sighting, counter, target));
        (
            Self {
                listen,
                copies,
                task,
            },
            reply,
        )
    }
}

async fn relay_copies(
    listener: TcpListener,
    garage: SocketAddr,
    sighting: oneshot::Sender<io::Result<()>>,
    counter: Arc<AtomicUsize>,
    target: String,
) {
    let mut sighting = Some(sighting);
    let mut connections = JoinSet::new();
    loop {
        let mut client = tokio::select! {
            _accepted = listener.accept() => _accepted.unwrap().0,
            _finished = connections.join_next(), if !connections.is_empty() => {
                _finished.unwrap().unwrap();
                continue;
            }
        };
        let Ok(Ok(request)) = timeout(Duration::from_secs(2), http_head(&mut client)).await else {
            continue;
        };
        let use_sighting = request.starts_with(b"PUT /checklist-managed/trash/held/")
            && request
                .windows(target.len())
                .any(|window| window == target.as_bytes());
        let held = if use_sighting {
            counter.fetch_add(1, Ordering::Relaxed);
            sighting.take()
        } else {
            None
        };
        connections.spawn(async move {
            let _ = relay_connection(client, garage, request, held).await;
        });
    }
}

impl Drop for CopyRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn relay_connection(
    mut client: TcpStream,
    garage: SocketAddr,
    mut request: Vec<u8>,
    held: Option<oneshot::Sender<io::Result<()>>>,
) -> io::Result<()> {
    // One signed request per connection. The added header is outside SigV4.
    request.truncate(request.len() - 2);
    request.extend_from_slice(b"Connection: close\r\n\r\n");
    let mut upstream = TcpStream::connect(garage).await?;
    upstream.write_all(&request).await?;
    if let Some(held) = held {
        let received = timeout(Duration::from_secs(8), http_head(&mut upstream)).await;
        let result = match received {
            Ok(Ok(response)) if response.starts_with(b"HTTP/1.1 200 ") => Ok(()),
            _ => Err(io::Error::other(
                "protected CopyObject did not return HTTP 200",
            )),
        };
        let _ = held.send(result);
        // Withhold the response until the fixture kills and reaps this worker.
        let _ = client.read_u8().await;
        return Ok(());
    }
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

async fn http_head(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut result = Vec::new();
    while result.len() < 8192 {
        result.push(stream.read_u8().await?);
        if result.ends_with(b"\r\n\r\n") {
            return Ok(result);
        }
    }
    Err(io::Error::other("fixture HTTP header exceeded 8192 bytes"))
}
