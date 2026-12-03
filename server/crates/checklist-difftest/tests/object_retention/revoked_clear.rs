use super::*;
use checklist_object_operations::backend::Locator;

type PausedCopy = (
    tokio::task::JoinHandle<Result<Step, Error>>,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
);

#[derive(Clone, Copy)]
pub(crate) enum RevokeAt {
    BeforeCopy,
    DuringCopy,
    AfterAdmission,
}

pub(crate) async fn clear_revoked(at: RevokeAt) {
    let g = Gear::new().await;
    let (object, live) = seed_revoked_clear_fixture(&g).await;
    let job = apply_clear_schedule(&g).await;
    let (mut permit, _) = claim(&g.f, job).await;
    let copy = pause_at_revocation_point(&g, at, permit).await;
    revoke_clear_grant(&g, at).await;
    if matches!(at, RevokeAt::AfterAdmission) {
        permit = reclaim_interrupted_worker(&g, job, permit).await;
    }
    finish_revoked_worker(&g, permit, copy).await;
    assert_revoked_clear_outcome(&g, job, object, &live, at).await;
}

async fn pause_trash_copy(
    g: &Gear,
) -> (
    Cleanup,
    oneshot::Receiver<()>,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let garage = env::var("CHECKLIST_TEST_S3_ADDR").unwrap();
    let (started, copying) = oneshot::channel();
    let (resume, waiting) = oneshot::channel();
    let proxy = tokio::spawn(async move {
        let mut pause = Some((started, waiting));
        let mut connections = tokio::task::JoinSet::new();
        loop {
            let (mut client, _) = listener.accept().await.unwrap();
            let request = read_proxy_header(&mut client).await;
            let header = std::str::from_utf8(&request).unwrap().to_ascii_lowercase();
            let wait = if header.contains("\r\nx-amz-copy-source:") {
                pause.take()
            } else {
                None
            };
            let garage = garage.clone();
            connections.spawn(forward_proxy_copy(client, garage, request, wait));
        }
    });
    let managed = ExactStorage::connect(
        &endpoint,
        "us-east-1",
        setting("KEY"),
        setting("SECRET"),
        None,
        setting("MANAGED"),
    )
    .unwrap();
    let cleanup = Cleanup::new(
        g.f.pool.clone(),
        g.f.store.identity().incarnation,
        managed,
        g.recovery.clone(),
    )
    .unwrap();
    (cleanup, copying, resume, proxy)
}

pub(crate) async fn restart_before_protected_copy() {
    let g = Gear::new().await;
    let [(object, live), (held, held_live)] = seed_restart_clear_fixture(&g).await;
    let job = apply_clear_schedule(&g).await;
    let (stopped, _) = claim(&g.f, job).await;
    let (replacement, lease, intent) = resume_protected_copy(&g, job, object, &live, stopped).await;
    assert_abandoned_copy_reclaimed(&g, held, &held_live, replacement).await;
    assert_eq!(g.cleanup.step(replacement).await.unwrap(), Step::Finished);
    g.f.store.complete_job(&lease).await.unwrap();
    assert_restarted_clear_result(&g, job, intent, &live).await;
}

async fn revoke_clear_grant(g: &Gear, at: RevokeAt) {
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1,revoked_at=clock_timestamp()
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(OWNER_ID)
    .execute(&g.f.pool)
    .await
    .unwrap();
    if matches!(at, RevokeAt::DuringCopy) {
        // A current grant does not revive an earlier exact signed authorization.
        sqlx::query(
            "UPDATE checklist.project_grants SET generation=generation+1,revoked_at=NULL
             WHERE project_id=$1 AND issuer_id=$2",
        )
        .bind(PROJECT)
        .bind(OWNER_ID)
        .execute(&g.f.pool)
        .await
        .unwrap();
    }
}

async fn reclaim_interrupted_worker(g: &Gear, job: Uuid, permit: WorkerPermit) -> WorkerPermit {
    sqlx::query(
        "UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()-interval '1 second'
             WHERE id=$1",
    )
    .bind(permit.job_id)
    .execute(&g.f.pool)
    .await
    .unwrap();
    claim(&g.f, job).await.0
}

async fn assert_revoked_clear_outcome(
    g: &Gear,
    job: Uuid,
    object: Uuid,
    live: &Locator,
    at: RevokeAt,
) {
    let (state, reason): (String, Option<String>) = sqlx::query_as(
        "SELECT state::text,reason::text FROM checklist.storage_job_items
         WHERE job_id=$1 AND section='clear_schedule' AND ordinal=0",
    )
    .bind(job.to_string())
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    if matches!(at, RevokeAt::AfterAdmission) {
        assert_eq!(state, "removed");
    } else {
        assert_eq!(state, "skipped");
        assert_eq!(reason.as_deref(), Some("authority_changed"));
    }
    let intent: Option<String> =
        sqlx::query_scalar("SELECT state FROM checklist.object_removal_intents WHERE object_id=$1")
            .bind(object)
            .fetch_optional(&g.f.pool)
            .await
            .unwrap();
    assert_eq!(
        intent.as_deref(),
        match at {
            RevokeAt::BeforeCopy => None,
            RevokeAt::DuringCopy => Some("abandoned"),
            RevokeAt::AfterAdmission => Some("reconciled"),
        }
    );
    assert_eq!(
        g.managed.absent(live).await.unwrap(),
        matches!(at, RevokeAt::AfterAdmission)
    );
}

async fn read_proxy_header(client: &mut TcpStream) -> Vec<u8> {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        assert!(request.len() < 8192);
        request.push(client.read_u8().await.unwrap());
    }
    request
}

async fn resume_protected_copy(
    g: &Gear,
    job: Uuid,
    object: Uuid,
    live: &Locator,
    stopped: WorkerPermit,
) -> (WorkerPermit, Lease, Uuid) {
    let (intent, trash) = reserve_trash(g, object, live, stopped).await;
    assert!(g.managed.absent(&trash).await.unwrap());
    sqlx::query("UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(stopped.job_id).execute(&g.f.pool).await.unwrap();
    let (replacement, lease) = claim(&g.f, job).await;
    assert_wrong_copy_preserved(g, &trash, live, replacement).await;
    assert_eq!(g.cleanup.step(replacement).await.unwrap(), Step::Admitted);
    assert!(!g.managed.absent(&trash).await.unwrap());
    assert_eq!(g.cleanup.step(replacement).await.unwrap(), Step::Recorded);
    (replacement, lease, intent)
}

async fn assert_abandoned_copy_reclaimed(
    g: &Gear,
    held: Uuid,
    held_live: &Locator,
    replacement: WorkerPermit,
) {
    let (abandoned, orphan) = reserve_trash(g, held, held_live, replacement).await;
    let proof = g
        .managed
        .upload_bytes(&orphan, b"keep these bytes")
        .await
        .unwrap();
    hold(&g.f.pool, held, "late-copy-hold").await.unwrap();
    assert_eq!(g.cleanup.step(replacement).await.unwrap(), Step::Recorded);
    assert_eq!(g.cleanup.due_abandoned(None).await.unwrap()[0].1, abandoned);
    g.cleanup.retire_abandoned(abandoned).await.unwrap();
    g.cleanup.retire_abandoned(abandoned).await.unwrap();
    assert!(g.cleanup.due_abandoned(None).await.unwrap().is_empty());
    assert!(g.managed.absent(&orphan).await.unwrap());
    g.managed
        .verify(&StoredObject {
            locator: held_live.clone(),
            proof,
        })
        .await
        .unwrap();
}

async fn assert_restarted_clear_result(g: &Gear, job: Uuid, intent: Uuid, live: &Locator) {
    let access = &g.f.owner.access_token;
    let result = g
        .routes
        .result(access, PROJECT, job, 0, None)
        .await
        .unwrap();
    assert_eq!(result["items"][0]["state"], "removed");
    assert_eq!(result["items"][1]["state"], "newly_held");
    assert_eq!(result["removed_bytes"], 18);
    assert!(g.managed.absent(live).await.unwrap());
    let (finished, due): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(
        "SELECT i.finished_at,o.trash_expires_at FROM checklist.object_removal_intents i
         JOIN checklist.objects o ON o.id=i.object_id WHERE i.id=$1",
    )
    .bind(intent)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!((due - finished).whole_hours(), 720);
}

async fn forward_proxy_copy(
    mut client: TcpStream,
    garage: String,
    mut request: Vec<u8>,
    pause: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
) {
    if let Some((started, waiting)) = pause {
        started.send(()).unwrap();
        waiting.await.unwrap();
    }
    request.truncate(request.len() - 2);
    request.extend_from_slice(b"Connection: close\r\n\r\n");
    let mut upstream = TcpStream::connect(garage).await.unwrap();
    upstream.write_all(&request).await.unwrap();
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
}

async fn apply_clear_schedule(g: &Gear) -> Uuid {
    let page = g
        .routes
        .create(&g.f.owner.access_token, PROJECT, &Filter::default(), None)
        .await
        .unwrap();
    g.apply(page.summary.id, &page.summary.digest).await
}

async fn pause_at_revocation_point(
    g: &Gear,
    at: RevokeAt,
    permit: WorkerPermit,
) -> Option<PausedCopy> {
    let mut copy = None;
    match at {
        RevokeAt::BeforeCopy => {}
        RevokeAt::DuringCopy => {
            let (cleanup, copying, resume, proxy) = pause_trash_copy(g).await;
            let worker = tokio::spawn(async move { cleanup.step(permit).await });
            tokio::time::timeout(Duration::from_secs(5), copying)
                .await
                .expect("copy request reached Garage proxy")
                .unwrap();
            copy = Some((worker, resume, proxy));
        }
        RevokeAt::AfterAdmission => {
            assert_eq!(g.cleanup.step(permit).await.unwrap(), Step::Admitted);
        }
    }
    copy
}

async fn finish_revoked_worker(g: &Gear, permit: WorkerPermit, copy: Option<PausedCopy>) {
    let step = if let Some((worker, resume, proxy)) = copy {
        resume.send(()).unwrap();
        let step = tokio::time::timeout(Duration::from_secs(10), worker)
            .await
            .unwrap()
            .unwrap();
        proxy.abort();
        assert!(proxy.await.unwrap_err().is_cancelled());
        step
    } else {
        g.cleanup.step(permit).await
    };
    assert_eq!(step.unwrap(), Step::Recorded);
    assert_eq!(g.cleanup.step(permit).await.unwrap(), Step::Finished);
}

async fn seed_restart_clear_fixture(g: &Gear) -> [(Uuid, Locator); 2] {
    ticket(&g.f.pool, "copy-restart", 300).await;
    let (object, live) = g.object("copy-restart", b"restart copy bytes").await;
    ticket(&g.f.pool, "late-hold", 290).await;
    let (held, held_live) = g.object("late-hold", b"keep these bytes").await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (backup, lease, run) = backup_start(g, &service).await;
    g.capture.begin(backup).await.unwrap();
    backup_finish(g, backup, &lease, &run, 2).await;
    [(object, live), (held, held_live)]
}

async fn assert_wrong_copy_preserved(
    g: &Gear,
    trash: &Locator,
    live: &Locator,
    replacement: WorkerPermit,
) {
    let unexpected = g
        .managed
        .upload_bytes(trash, b"wrong target bytes")
        .await
        .unwrap();
    assert!(matches!(
        g.cleanup.step(replacement).await,
        Err(Error::Unproved)
    ));
    g.managed
        .verify(&StoredObject {
            locator: trash.clone(),
            proof: unexpected,
        })
        .await
        .unwrap();
    assert!(!g.managed.absent(live).await.unwrap());
    g.managed.remove(trash).await.unwrap();
}

async fn seed_revoked_clear_fixture(g: &Gear) -> (Uuid, Locator) {
    ticket(&g.f.pool, "revoked-clear", 300).await;
    let (object, live) = g.object("revoked-clear", b"exact clear target").await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (backup, lease, run) = backup_start(g, &service).await;
    g.capture.begin(backup).await.unwrap();
    backup_finish(g, backup, &lease, &run, 1).await;
    (object, live)
}
