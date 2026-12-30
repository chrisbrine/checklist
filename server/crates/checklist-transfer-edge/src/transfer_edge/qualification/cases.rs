use super::*;
use crate::transfer_edge::GLOBAL_LIMIT;
use std::{future::poll_fn, pin::pin, task::Poll};

mod exact;
mod put_revocation;
pub(super) use exact::exact;

const ADMISSION_BYTES: usize = 64 * 1024;

pub(super) async fn capacity(fx: &Fixture) {
    let front = fx.edge(fx.garage, Duration::from_secs(900)).await;
    let peer = fx.edge(fx.garage, Duration::from_secs(900)).await;
    let (mut held, idle) = fill_issuer_capacity(fx, &front, &peer).await;
    fill_global_capacity(fx, &front, &peer, &mut held).await;
    let saturated = rss();
    verify_capacity_recovery(fx, &peer, held).await;
    println!(
        "2C capacity across two edge instances: 2/issuer, 32 globally, 33rd refused, 2 MiB reserved, recovery after both ends: pass"
    );
    println!(
        "2C RSS KiB (component gate process, 2 Edges + fixture): idle={idle}, 32 admitted={saturated}, peak socket output bytes={}",
        crate::transfer_edge::transport::PEAK_OUTPUT.load(std::sync::atomic::Ordering::Relaxed)
    );
}

async fn fill_issuer_capacity(
    fx: &Fixture,
    front: &Gateway,
    peer: &Gateway,
) -> (Vec<TlsStream<TcpStream>>, u64) {
    let mut held = Vec::new();
    let first_issuer = fx.issuer().await;
    let first_upload = fx.put(&first_issuer, 1_048_576, [0; 32]).await;
    let second_upload = fx.put(&first_issuer, 1_048_576, [0; 32]).await;
    let idle = rss();
    held.push(admitted_stall(fx, front, &first_upload.grant).await);
    fx.wait_admissions(1).await;
    held.push(admitted_stall(fx, peer, &second_upload.grant).await);
    fx.wait_admissions(2).await;
    let mut replay = stall(fx, peer, &first_upload.grant).await;
    assert_eq!(status(&mut replay).await, 429);
    let third = fx.put(&first_issuer, 1_048_576, [0; 32]).await;
    let _over_issuer = refused_upload_at_capacity(fx, front, &third.grant).await;
    (held, idle)
}

async fn fill_global_capacity(
    fx: &Fixture,
    front: &Gateway,
    peer: &Gateway,
    held: &mut Vec<TlsStream<TcpStream>>,
) {
    for _ in 1..GLOBAL_LIMIT / 2 {
        let issuer = fx.issuer().await;
        for edge in [front, peer] {
            let upload = fx.put(&issuer, 1_048_576, [0; 32]).await;
            held.push(admitted_stall(fx, edge, &upload.grant).await);
            fx.wait_admissions(held.len() as i64).await;
        }
    }
}

async fn verify_capacity_recovery(
    fx: &Fixture,
    peer: &Gateway,
    mut held: Vec<TlsStream<TcpStream>>,
) {
    let capped = u64::from(GLOBAL_LIMIT) * ADMISSION_BYTES as u64;
    assert_eq!(capped, 2 * 1024 * 1024);
    let extra = fx.put(&fx.issuer().await, 1_048_576, [0; 32]).await;
    let _over_global = refused_upload_at_capacity(fx, peer, &extra.grant).await;
    assert_eq!(fx.admissions(None, true).await, 32);

    drop(held.pop());
    fx.wait_admissions(31).await;
    let recovery = admitted_stall(fx, peer, &extra.grant).await;
    fx.wait_admissions(32).await;
    drop(recovery);
    drop(held);
    fx.wait_admissions(0).await;
    let unfinished: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.transfer_admissions
         WHERE finished_at IS NULL OR edge_ended_at IS NULL OR proxy_ended_at IS NULL",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(unfinished, 0);
}

async fn refused_upload_at_capacity(
    fx: &Fixture,
    edge: &Gateway,
    grant: &SignedTransfer,
) -> TlsStream<TcpStream> {
    let mut response = stall(fx, edge, grant).await;
    assert_eq!(status(&mut response).await, 429);
    assert_eq!(fx.admissions(Some(id(grant)), false).await, 0);
    response
}

pub(super) async fn stall(
    fx: &Fixture,
    gateway: &Gateway,
    grant: &SignedTransfer,
) -> TlsStream<TcpStream> {
    let mut tls = fx.raw(gateway).await;
    tls.write_all(head(grant, "PUT", "Content-Length: 1048576\r\n").as_bytes())
        .await
        .unwrap();
    tls.write_all(&[0u8; 8192]).await.unwrap();
    tls
}

pub(super) async fn admitted_stall(
    fx: &Fixture,
    gateway: &Gateway,
    grant: &SignedTransfer,
) -> TlsStream<TcpStream> {
    // The two-connection control lane can refuse admission while existing
    // streams recheck. Retry only a proved pre-admission 429, never an upload
    // already admitted: its one-shot grant cannot be reused.
    tokio::time::timeout(Duration::from_secs(5), retry_admitted_stall(fx, gateway, grant))
        .await.expect("capacity fixture did not obtain a durable admission")
}

async fn retry_admitted_stall(fx: &Fixture, gateway: &Gateway, grant: &SignedTransfer) -> TlsStream<TcpStream> {
    loop {
        let mut wire = stall(fx, gateway, grant).await;
        let Some(refusal) = capacity_refusal(fx, grant, &mut wire).await else { return wire };
        assert_eq!(refusal, 429);
        assert_eq!(fx.admissions(Some(id(grant)), false).await, 0);
        drop(wire);
        sleep(Duration::from_millis(20)).await;
    }
}

async fn capacity_refusal(
    fx: &Fixture,
    grant: &SignedTransfer,
    wire: &mut TlsStream<TcpStream>,
) -> Option<u16> {
    let mut admission = pin!(wait_grant_admission(fx, grant));
    let mut refusal = pin!(status(wire));
    poll_fn(|context| {
        if admission.as_mut().poll(context).is_ready() {
            Poll::Ready(None)
        } else {
            refusal.as_mut().poll(context).map(Some)
        }
    })
    .await
}

async fn wait_grant_admission(fx: &Fixture, grant: &SignedTransfer) {
    while fx.admissions(Some(id(grant)), true).await == 0 {
        sleep(Duration::from_millis(20)).await;
    }
}

fn rss() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

pub(super) async fn deadline_and_revocation(fx: &Fixture) {
    let object = fx.object(&[9; 16_384], "available").await;
    let issuer = fx.issuer().await;
    let elapsed = verify_deadline(fx, &object, &issuer).await;
    reject_substituted_full_response(fx, &object, &issuer).await;
    for fence in [Fence::Project, Fence::Issuer, Fence::Primary] {
        verify_revoked_range(fx, &object, fence).await;
    }
    let put = put_revocation::verify_all(fx).await;
    println!(
        "2C expired grant, {:.0} ms hard deadline, {put:.0} s 1 MiB PUT deadline, backend 200 substitution, GET and PUT project/issuer revocation and failed recheck: pass",
        elapsed.as_secs_f64() * 1000.0
    );
}

async fn verify_deadline(fx: &Fixture, object: &Object, issuer: &str) -> Duration {
    let gateway = fx.edge(fx.garage, Duration::from_secs(2)).await;
    verify_expired_read(fx, &gateway, object, issuer).await;
    let upload = fx.put(issuer, 1_048_576, [0; 32]).await;
    let start = Instant::now();
    let mut timed = stall(fx, &gateway, &upload.grant).await;
    fx.wait_admissions(1).await;
    let mut one = [0];
    let next = tokio::time::timeout(Duration::from_secs(3), timed.read(&mut one))
        .await
        .unwrap();
    assert!(
        matches!(next, Ok(0) | Err(_)),
        "stalled transfer must close"
    );
    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_millis(1850) && elapsed < Duration::from_millis(2600),
        "{elapsed:?}"
    );
    fx.wait_admissions(0).await;
    elapsed
}

async fn verify_expired_read(fx: &Fixture, edge: &Gateway, object: &Object, issuer: &str) {
    let expiring = fx.read(issuer, object, None, Duration::from_secs(1)).await;
    sleep(Duration::from_millis(1300)).await;
    assert_eq!(edge.get(&expiring).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(fx.admissions(Some(id(&expiring)), false).await, 0);
}

async fn reject_substituted_full_response(fx: &Fixture, object: &Object, issuer: &str) {
    let ranged = fx
        .read(
            issuer,
            object,
            Some(ReadRange::new(0, 8191).unwrap()),
            Duration::from_secs(30),
        )
        .await;
    let (addr, _, task) = mock_origin(false).await;
    let gateway = fx.edge(addr, Duration::from_secs(8)).await;
    assert_eq!(gateway.get(&ranged).await.status(), StatusCode::BAD_GATEWAY);
    task.await.unwrap();
    fx.wait_admissions(0).await;
}

#[derive(Debug)]
enum Fence {
    Project,
    Issuer,
    Primary,
}

async fn verify_revoked_range(fx: &Fixture, object: &Object, fence: Fence) {
    let issuer = fx.issuer().await;
    let signed = fx
        .read(
            &issuer,
            object,
            Some(ReadRange::new(0, 8191).unwrap()),
            Duration::from_secs(30),
        )
        .await;
    let (addr, resume, task) = mock_origin(true).await;
    let gateway = fx.edge(addr, Duration::from_secs(8)).await;
    let mut response = gateway.get(&signed).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let first = response.chunk().await.unwrap().unwrap();
    assert_eq!(&first[..], &[7; 1024]);
    let block = fail_recheck(fx, &issuer, &fence).await;
    resume.send(()).unwrap();
    assert!(
        response.chunk().await.is_err(),
        "no bytes after {fence:?} fence failure"
    );
    drop(block);
    task.await.unwrap();
    fx.wait_admissions(0).await;
    assert_read_hold_preserved(fx, &signed).await;
}

async fn assert_read_hold_preserved(fx: &Fixture, grant: &SignedTransfer) {
    let hold_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.storage_holds h
         JOIN checklist.transfer_grants g ON g.hold_id=h.id WHERE g.id=$1 AND h.state='active')",
    )
    .bind(id(grant))
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert!(hold_exists, "the edge must preserve the hold");
}

async fn fail_recheck(
    fx: &Fixture,
    issuer: &str,
    fence: &Fence,
) -> Option<sqlx::Transaction<'static, sqlx::Postgres>> {
    match fence {
        Fence::Project => {
            revoke_project_grant(fx, issuer).await;
            None
        }
        Fence::Issuer => {
            sqlx::query(
                "UPDATE checklist.issuer_bindings SET revoked_at=clock_timestamp(), generation=generation+1 WHERE id=$1",
            )
            .bind(issuer)
            .execute(&fx.pool)
            .await
            .unwrap();
            None
        }
        Fence::Primary => {
            let mut tx = fx.pool.begin().await.unwrap();
            sqlx::query("SELECT id FROM checklist.issuer_bindings WHERE id=$1 FOR UPDATE")
                .bind(issuer)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            Some(tx)
        }
    }
}

async fn revoke_project_grant(fx: &Fixture, issuer: &str) {
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp(), generation=generation+1
                 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(&fx.project)
    .bind(issuer)
    .execute(&fx.pool)
    .await
    .unwrap();
}

async fn mock_origin(
    partial: bool,
) -> (SocketAddr, tokio::sync::oneshot::Sender<()>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (send, wait) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut io, _) = listener.accept().await.unwrap();
        let mut bytes = [0; 4096];
        let mut used = 0;
        while !bytes[..used].ends_with(b"\r\n\r\n") {
            let n = io.read(&mut bytes[used..]).await.unwrap();
            assert_ne!(n, 0);
            used += n;
        }
        if partial {
            io.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-8191/16384\r\nContent-Length: 8192\r\nConnection: close\r\n\r\n").await.unwrap();
            io.write_all(&[7; 1024]).await.unwrap();
            wait.await.unwrap();
            let _ = io.write_all(&[8; 7168]).await;
        } else {
            io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8192\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        }
    });
    (address, send, task)
}

pub(super) async fn prefix_lifecycle(fx: &Fixture) {
    let intent = Uuid::new_v4();
    for name in [
        format!("trash/held/2026-01-01/{intent}/{intent}"),
        format!("trash/expire/{intent}/{intent}"),
        format!("trash/expire-control/{intent}/{intent}"),
    ] {
        fx.raw_garage
            .put_object()
            .bucket(MANAGED)
            .key(&name)
            .body(b"prefix fixture".to_vec().into())
            .send()
            .await
            .unwrap_or_else(|_| panic!("fixture trash PUT"));
    }
    fx.maintenance
        .configure_released_trash_expiry(1)
        .await
        .unwrap();
    let result = fx
        .raw_garage
        .get_bucket_lifecycle_configuration()
        .bucket(MANAGED)
        .send()
        .await
        .unwrap_or_else(|_| panic!("Garage lifecycle readback"));
    let [rule] = result.rules() else {
        panic!("one managed lifecycle rule")
    };
    assert_eq!(rule.status().as_str(), "Enabled");
    assert_eq!(rule.expiration().unwrap().days(), Some(1));
    let filter = rule.filter().unwrap();
    assert_eq!(filter.prefix(), Some("trash/expire/"));
    assert!(filter.tag().is_none() && filter.and().is_none());
    println!(
        "2C Garage lifecycle accepts and returns the enabled one-day trash/expire/ prefix, with no tag filter: pass"
    );
}

pub(super) async fn slow_reader(fx: &Fixture) {
    let body = vec![7; 4 * 1024 * 1024];
    let object = fx.object(&body, "available").await;
    let issuer = fx.issuer().await;
    let signed = fx
        .read(&issuer, &object, None, Duration::from_secs(60))
        .await;
    let gateway = fx.edge(fx.garage, Duration::from_secs(30)).await;
    let tcp = tokio::net::TcpSocket::new_v4().unwrap();
    tcp.set_recv_buffer_size(4 * 1024).unwrap();
    let socket = tcp.connect(gateway.address).await.unwrap();
    let mut client = TlsConnector::from(fx.tls.clone())
        .connect(ServerName::try_from(HOST).unwrap(), socket)
        .await
        .unwrap();
    client
        .write_all(head(&signed, "GET", "").as_bytes())
        .await
        .unwrap();
    assert_eq!(status(&mut client).await, 200);
    fx.wait_admissions(1).await;
    // Let the deliberately tiny receive window stop the sending side after
    // headers and part of the response. Check priority and revocation while stalled.
    sleep(Duration::from_millis(250)).await;
    revoke_project_grant(fx, &issuer).await;
    fx.wait_admissions(0).await;
    verify_revoked_reader(client).await;
}

async fn verify_revoked_reader(client: TlsStream<TcpStream>) {
    let mut buffered = Vec::new();
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        client
            .take(ADMISSION_BYTES as u64 + 1)
            .read_to_end(&mut buffered),
    )
    .await
    .unwrap();
    assert!(
        buffered.len() <= ADMISSION_BYTES,
        "unexpected output beyond the bounded slow-reader fixture"
    );
    println!(
        "2C slow Garage GET: revoked a stalled client, released both ends, {} already delivered bytes remained readable",
        buffered.len()
    );
}
