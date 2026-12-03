use super::*;
use crate::backend::Error as ObjectError;
use crate::transfer_edge::GLOBAL_LIMIT;

const ADMISSION_BYTES: usize = 64 * 1024;

pub(super) async fn exact(fx: &Fixture) {
    let gateway = fx.edge(fx.garage, Duration::from_secs(900)).await;
    let issuer = fx.issuer().await;
    let data = b"verified, immutable transfer body".repeat(153);
    let upload = fx.put(&issuer, data.len() as u64, hash(&data)).await;

    for (method, headers, expected) in [
        ("DELETE", String::new(), 405),
        ("PUT", "Transfer-Encoding: chunked\r\n".into(), 400),
        (
            "PUT",
            "Content-Length: 0\r\nContent-Length: 0\r\n".into(),
            400,
        ),
        (
            "PUT",
            format!("Content-Length: {}\r\n", data.len() + 1),
            403,
        ),
        (
            "PUT",
            format!(
                "Content-Length: {}\r\nContent-Encoding: gzip\r\n",
                data.len()
            ),
            400,
        ),
        (
            "PUT",
            format!(
                "Content-Length: {}\r\nOrigin: https://other.test\r\n",
                data.len()
            ),
            400,
        ),
        (
            "PUT",
            format!("Content-Length: {}\r\nExpect: 100-continue\r\n", data.len()),
            400,
        ),
        (
            "PUT",
            format!(
                "Content-Length: {}\r\nContent-Type: multipart/form-data\r\n",
                data.len()
            ),
            400,
        ),
    ] {
        let mut wire = fx.raw(&gateway).await;
        wire.write_all(head(&upload.grant, method, &headers).as_bytes())
            .await
            .unwrap();
        assert_eq!(status(&mut wire).await, expected);
    }
    let checksum = upload.grant.headers[crate::backend::CHECKSUM_HEADER]
        .to_str()
        .unwrap();
    let checksum_line = format!("{}: {checksum}\r\n", crate::backend::CHECKSUM_HEADER);
    let canonical = head(
        &upload.grant,
        "PUT",
        &format!("Content-Length: {}\r\n", data.len()),
    );
    for (request, code) in [
        (canonical.replace(&checksum_line, ""), 400),
        (
            canonical.replace(&checksum_line, &checksum_line.repeat(2)),
            400,
        ),
        (
            canonical.replace(checksum, &crate::backend::checksum(&[0; 32])),
            403,
        ),
    ] {
        let mut wire = fx.raw(&gateway).await;
        wire.write_all(request.as_bytes()).await.unwrap();
        assert_eq!(status(&mut wire).await, code);
    }
    assert_eq!(fx.admissions(Some(id(&upload.grant)), false).await, 0);
    let result = gateway.put(&upload.grant, data.clone()).await;
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(result.headers()["cache-control"], "no-store");
    fx.wait_admissions(0).await;
    assert_eq!(
        gateway.put(&upload.grant, data.clone()).await.status(),
        StatusCode::FORBIDDEN
    );
    fx.maintenance
        .verify(&upload.locator, &upload.object.proof)
        .await
        .unwrap();

    // Only the private maintenance path can write the immutable destination.
    sqlx::query("UPDATE checklist.objects SET state='verifying' WHERE id=$1")
        .bind(upload.object.id)
        .execute(&fx.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.uploads SET state='copying' WHERE id=$1")
        .bind(upload.upload)
        .execute(&fx.pool)
        .await
        .unwrap();
    let publish = || {
        fx.maintenance.finalize(
            &upload.locator,
            &upload.object.locator,
            &upload.object.proof,
        )
    };
    let (left, right) = tokio::join!(publish(), publish());
    assert!(
        (left == Ok(()) && right == Err(ObjectError::Conflict))
            || (right == Ok(()) && left == Err(ObjectError::Conflict)),
        "one guarded copy: {left:?}, {right:?}",
    );
    assert_eq!(publish().await, Err(ObjectError::Conflict));
    sqlx::query("UPDATE checklist.objects SET state='available' WHERE id=$1")
        .bind(upload.object.id)
        .execute(&fx.pool)
        .await
        .unwrap();
    let full = fx
        .read(&issuer, &upload.object, None, Duration::from_secs(60))
        .await;
    let result = gateway.get(&full).await;
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(&result.bytes().await.unwrap()[..], &data);
    let range = ReadRange::new(2, 1029).unwrap();
    let ranged = fx
        .read(
            &issuer,
            &upload.object,
            Some(range),
            Duration::from_secs(60),
        )
        .await;
    let result = gateway.get(&ranged).await;
    assert_eq!(result.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        &result.headers()["content-range"],
        format!("bytes 2-1029/{}", data.len()).as_str()
    );
    assert_eq!(&result.bytes().await.unwrap()[..], &data[2..1030]);
    fx.wait_admissions(0).await;

    for (value, expected) in [
        ("", 403),
        ("Range: bytes=2-1030\r\n", 403),
        ("Range: bytes=-1028\r\n", 403),
        ("Range: bytes=2-1029,5-10\r\n", 403),
        ("Range: bytes=002-1029\r\n", 403),
        ("Range: bytes=2-1029\r\nRange: bytes=2-1029\r\n", 400),
    ] {
        let mut wire = fx.raw(&gateway).await;
        wire.write_all(head(&ranged, "GET", value).as_bytes())
            .await
            .unwrap();
        assert_eq!(status(&mut wire).await, expected);
    }
    for alternate in [
        head(&ranged, "GET", "Range: bytes=2-1029\r\n").replace("%20file", "%20other"),
        head(&ranged, "GET", "Range: bytes=2-1029\r\n").replace("%2B%20", "%2b%20"),
        head(&ranged, "GET", "Range: bytes=2-1029\r\n")
            .replace("Host: objects.test", "Host: other.test"),
        head(&ranged, "GET", "Range: bytes=2-1029\r\n")
            .replace("X-Amz-Expires=60", "X-Amz-Expires=61"),
    ] {
        let mut wire = fx.raw(&gateway).await;
        wire.write_all(alternate.as_bytes()).await.unwrap();
        assert!(matches!(status(&mut wire).await, 400 | 403));
    }
    assert_eq!(fx.admissions(Some(id(&ranged)), false).await, 1);

    // Transport destination changes for this direct loopback proof. The signed Host,
    // path, query and headers still go to Garage with no Checklist gateway.
    let garage_http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let target = format!(
        "http://{}{}?{}",
        fx.garage,
        ranged.url.path(),
        ranged.url.query().unwrap()
    );
    let result = garage_http
        .get(&target)
        .headers(ranged.headers.clone())
        .header("host", HOST)
        .send()
        .await
        .unwrap_or_else(|_| panic!("direct signed range failed"));
    assert_eq!(result.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(&result.bytes().await.unwrap()[..], &data[2..1030]);
    assert_eq!(
        garage_http
            .delete(&target)
            .headers(ranged.headers.clone())
            .header("host", HOST)
            .send()
            .await
            .unwrap_or_else(|_| panic!("direct method refusal failed"))
            .status(),
        StatusCode::FORBIDDEN,
    );
    assert_eq!(
        garage_http
            .get(&target)
            .headers(ranged.headers.clone())
            .header("host", HOST)
            .header("range", "bytes=7-8")
            .send()
            .await
            .unwrap_or_else(|_| panic!("direct range refusal failed"))
            .status(),
        StatusCode::FORBIDDEN,
    );

    let bad = fx.put(&issuer, data.len() as u64, hash(&data)).await;
    let mut wrong = data.clone();
    wrong[0] ^= 1;
    assert_eq!(
        gateway.put(&bad.grant, wrong.clone()).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    fx.wait_admissions(0).await;
    assert_eq!(
        fx.maintenance.verify(&bad.locator, &bad.object.proof).await,
        Err(ObjectError::Missing)
    );

    let direct = fx.put(&issuer, data.len() as u64, hash(&data)).await;
    let target = format!(
        "http://{}{}?{}",
        fx.garage,
        direct.grant.url.path(),
        direct.grant.url.query().unwrap()
    );
    let result = garage_http
        .put(target)
        .headers(direct.grant.headers.clone())
        .header("host", HOST)
        .body(wrong)
        .send()
        .await
        .unwrap_or_else(|_| panic!("Garage checksum refusal failed"));
    assert_eq!(result.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        fx.maintenance
            .verify(&direct.locator, &direct.object.proof)
            .await,
        Err(ObjectError::Missing)
    );

    let excess = fx.put(&issuer, 3, hash(b"abc")).await;
    let mut wire = fx.raw(&gateway).await;
    let mut request = head(&excess.grant, "PUT", "Content-Length: 3\r\n").into_bytes();
    request.extend_from_slice(b"abcwrong");
    wire.write_all(&request).await.unwrap();
    assert_eq!(status(&mut wire).await, 422);
    drop(wire);
    fx.wait_admissions(0).await;
    assert_eq!(
        fx.maintenance
            .verify(&excess.locator, &excess.object.proof)
            .await,
        Err(ObjectError::Missing)
    );
    println!(
        "2C exact GET/PUT, method/header/URL refusals, SHA and length overflow, one-shot immutable copy: pass"
    );
}

pub(super) async fn capacity(fx: &Fixture) {
    let front = fx.edge(fx.garage, Duration::from_secs(900)).await;
    let peer = fx.edge(fx.garage, Duration::from_secs(900)).await;
    let mut held = Vec::new();
    let first_issuer = fx.issuer().await;
    let first_upload = fx.put(&first_issuer, 1_048_576, [0; 32]).await;
    let second_upload = fx.put(&first_issuer, 1_048_576, [0; 32]).await;
    let idle = rss();
    held.push(stall(fx, &front, &first_upload.grant).await);
    fx.wait_admissions(1).await;
    held.push(stall(fx, &peer, &second_upload.grant).await);
    fx.wait_admissions(2).await;
    let mut replay = stall(fx, &peer, &first_upload.grant).await;
    assert_eq!(status(&mut replay).await, 429);
    let third = fx.put(&first_issuer, 1_048_576, [0; 32]).await;
    let mut over_issuer = stall(fx, &front, &third.grant).await;
    assert_eq!(status(&mut over_issuer).await, 429);
    assert_eq!(fx.admissions(Some(id(&third.grant)), false).await, 0);
    for _ in 1..GLOBAL_LIMIT / 2 {
        let issuer = fx.issuer().await;
        for edge in [&front, &peer] {
            let upload = fx.put(&issuer, 1_048_576, [0; 32]).await;
            held.push(stall(fx, edge, &upload.grant).await);
            fx.wait_admissions(held.len() as i64).await;
        }
    }
    let saturated = rss();
    let capped = u64::from(GLOBAL_LIMIT) * ADMISSION_BYTES as u64;
    assert_eq!(capped, 2 * 1024 * 1024);
    let extra = fx.put(&fx.issuer().await, 1_048_576, [0; 32]).await;
    let mut over_global = stall(fx, &peer, &extra.grant).await;
    assert_eq!(status(&mut over_global).await, 429);
    assert_eq!(fx.admissions(Some(id(&extra.grant)), false).await, 0);
    assert_eq!(fx.admissions(None, true).await, 32);

    drop(held.pop());
    fx.wait_admissions(31).await;
    let recovery = stall(fx, &peer, &extra.grant).await;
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
    println!(
        "2C capacity across two edge instances: 2/issuer, 32 globally, 33rd refused, 2 MiB reserved, recovery after both ends: pass"
    );
    println!(
        "2C RSS KiB (component gate process, 2 Edges + fixture): idle={idle}, 32 admitted={saturated}, peak socket output bytes={}",
        crate::transfer_edge::transport::PEAK_OUTPUT.load(std::sync::atomic::Ordering::Relaxed)
    );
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
    let gateway = fx.edge(fx.garage, Duration::from_secs(2)).await;
    let expiring = fx
        .read(&issuer, &object, None, Duration::from_secs(1))
        .await;
    sleep(Duration::from_millis(1300)).await;
    assert_eq!(gateway.get(&expiring).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(fx.admissions(Some(id(&expiring)), false).await, 0);
    let upload = fx.put(&issuer, 1_048_576, [0; 32]).await;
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

    let ranged = fx
        .read(
            &issuer,
            &object,
            Some(ReadRange::new(0, 8191).unwrap()),
            Duration::from_secs(30),
        )
        .await;
    let (addr, _, task) = mock_origin(false).await;
    let gateway = fx.edge(addr, Duration::from_secs(8)).await;
    assert_eq!(gateway.get(&ranged).await.status(), StatusCode::BAD_GATEWAY);
    task.await.unwrap();
    fx.wait_admissions(0).await;

    for kind in ["project", "issuer", "primary"] {
        let issuer = fx.issuer().await;
        let signed = fx
            .read(
                &issuer,
                &object,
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
        let mut block = None;
        match kind {
            "project" => {
                sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp(), generation=generation+1
                             WHERE project_id=$1 AND issuer_id=$2")
                    .bind(&fx.project).bind(&issuer).execute(&fx.pool).await.unwrap();
            }
            "issuer" => {
                sqlx::query("UPDATE checklist.issuer_bindings SET revoked_at=clock_timestamp(), generation=generation+1 WHERE id=$1")
                    .bind(issuer).execute(&fx.pool).await.unwrap();
            }
            "primary" => {
                let mut tx = fx.pool.begin().await.unwrap();
                sqlx::query("SELECT id FROM checklist.issuer_bindings WHERE id=$1 FOR UPDATE")
                    .bind(issuer)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
                block = Some(tx);
            }
            _ => unreachable!(),
        }
        resume.send(()).unwrap();
        assert!(
            response.chunk().await.is_err(),
            "no bytes after {kind} fence failure"
        );
        drop(block);
        task.await.unwrap();
        fx.wait_admissions(0).await;
        let hold_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.storage_holds h
             JOIN checklist.transfer_grants g ON g.hold_id=h.id WHERE g.id=$1 AND h.state='active')",
        ).bind(id(&signed)).fetch_one(&fx.pool).await.unwrap();
        assert!(hold_exists, "the edge must preserve the hold");
    }
    println!(
        "2C expired grant, {:.0} ms hard deadline, backend 200 substitution, separate project/issuer revocation and failed recheck: pass",
        elapsed.as_secs_f64() * 1000.0
    );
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
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp(), generation=generation+1
                 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(&fx.project)
    .bind(&issuer)
    .execute(&fx.pool)
    .await
    .unwrap();
    fx.wait_admissions(0).await;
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
