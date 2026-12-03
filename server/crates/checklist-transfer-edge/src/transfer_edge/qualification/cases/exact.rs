use super::super::*;
use crate::backend::Error as ObjectError;

pub(in super::super) async fn exact(fx: &Fixture) {
    let gateway = fx.edge(fx.garage, Duration::from_secs(900)).await;
    let issuer = fx.issuer().await;
    let data = b"verified, immutable transfer body".repeat(153);
    let upload = fx.put(&issuer, data.len() as u64, hash(&data)).await;
    reject_invalid_put_headers(fx, &gateway, &upload.grant, data.len()).await;
    reject_invalid_checksum(fx, &gateway, &upload.grant, data.len()).await;
    verify_single_upload(fx, &gateway, &upload, &data).await;
    publish_once(fx, &upload).await;

    let ranged = read_exact_bytes(fx, &gateway, &issuer, &upload.object, &data).await;
    reject_modified_range(fx, &gateway, &ranged).await;
    let garage_http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    verify_direct_range(fx, &garage_http, &ranged, &data).await;
    reject_bad_checksum(fx, &gateway, &garage_http, &issuer, &data).await;
    reject_excess_body(fx, &gateway, &issuer).await;
    println!(
        "2C exact GET/PUT, method/header/URL refusals, SHA and length overflow, one-shot immutable copy: pass"
    );
}

async fn reject_invalid_put_headers(
    fx: &Fixture,
    gateway: &Gateway,
    grant: &SignedTransfer,
    bytes: usize,
) {
    for (method, headers, expected) in [
        ("DELETE", String::new(), 405),
        ("PUT", "Transfer-Encoding: chunked\r\n".into(), 400),
        (
            "PUT",
            "Content-Length: 0\r\nContent-Length: 0\r\n".into(),
            400,
        ),
        ("PUT", format!("Content-Length: {}\r\n", bytes + 1), 403),
        (
            "PUT",
            format!("Content-Length: {}\r\nContent-Encoding: gzip\r\n", bytes),
            400,
        ),
        (
            "PUT",
            format!(
                "Content-Length: {}\r\nOrigin: https://other.test\r\n",
                bytes
            ),
            400,
        ),
        (
            "PUT",
            format!("Content-Length: {}\r\nExpect: 100-continue\r\n", bytes),
            400,
        ),
        (
            "PUT",
            format!(
                "Content-Length: {}\r\nContent-Type: multipart/form-data\r\n",
                bytes
            ),
            400,
        ),
    ] {
        let mut wire = fx.raw(gateway).await;
        wire.write_all(head(grant, method, &headers).as_bytes())
            .await
            .unwrap();
        assert_eq!(status(&mut wire).await, expected);
    }
}

async fn reject_invalid_checksum(
    fx: &Fixture,
    gateway: &Gateway,
    grant: &SignedTransfer,
    bytes: usize,
) {
    let checksum = grant.headers[crate::backend::CHECKSUM_HEADER]
        .to_str()
        .unwrap();
    let checksum_line = format!("{}: {checksum}\r\n", crate::backend::CHECKSUM_HEADER);
    let canonical = head(grant, "PUT", &format!("Content-Length: {}\r\n", bytes));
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
        let mut wire = fx.raw(gateway).await;
        wire.write_all(request.as_bytes()).await.unwrap();
        assert_eq!(status(&mut wire).await, code);
    }
    assert_eq!(fx.admissions(Some(id(grant)), false).await, 0);
}

async fn verify_single_upload(fx: &Fixture, gateway: &Gateway, upload: &Put, data: &[u8]) {
    let result = gateway.put(&upload.grant, data.to_vec()).await;
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(result.headers()["cache-control"], "no-store");
    fx.wait_admissions(0).await;
    assert_eq!(
        gateway.put(&upload.grant, data.to_vec()).await.status(),
        StatusCode::FORBIDDEN
    );
    fx.maintenance
        .verify(&upload.locator, &upload.object.proof)
        .await
        .unwrap();
}

async fn publish_once(fx: &Fixture, upload: &Put) {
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
}

async fn read_exact_bytes(
    fx: &Fixture,
    gateway: &Gateway,
    issuer: &str,
    object: &Object,
    data: &[u8],
) -> SignedTransfer {
    let full = fx.read(issuer, object, None, Duration::from_secs(60)).await;
    let result = gateway.get(&full).await;
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(&result.bytes().await.unwrap()[..], data);
    let range = ReadRange::new(2, 1029).unwrap();
    let ranged = fx
        .read(issuer, object, Some(range), Duration::from_secs(60))
        .await;
    let result = gateway.get(&ranged).await;
    assert_eq!(result.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        &result.headers()["content-range"],
        format!("bytes 2-1029/{}", data.len()).as_str()
    );
    assert_eq!(&result.bytes().await.unwrap()[..], &data[2..1030]);
    fx.wait_admissions(0).await;
    ranged
}

async fn reject_modified_range(fx: &Fixture, gateway: &Gateway, ranged: &SignedTransfer) {
    for (value, expected) in [
        ("", 403),
        ("Range: bytes=2-1030\r\n", 403),
        ("Range: bytes=-1028\r\n", 403),
        ("Range: bytes=2-1029,5-10\r\n", 403),
        ("Range: bytes=002-1029\r\n", 403),
        ("Range: bytes=2-1029\r\nRange: bytes=2-1029\r\n", 400),
    ] {
        let mut wire = fx.raw(gateway).await;
        wire.write_all(head(ranged, "GET", value).as_bytes())
            .await
            .unwrap();
        assert_eq!(status(&mut wire).await, expected);
    }
    for alternate in [
        head(ranged, "GET", "Range: bytes=2-1029\r\n").replace("%20file", "%20other"),
        head(ranged, "GET", "Range: bytes=2-1029\r\n").replace("%2B%20", "%2b%20"),
        head(ranged, "GET", "Range: bytes=2-1029\r\n")
            .replace("Host: objects.test", "Host: other.test"),
        head(ranged, "GET", "Range: bytes=2-1029\r\n")
            .replace("X-Amz-Expires=60", "X-Amz-Expires=61"),
    ] {
        let mut wire = fx.raw(gateway).await;
        wire.write_all(alternate.as_bytes()).await.unwrap();
        assert!(matches!(status(&mut wire).await, 400 | 403));
    }
    assert_eq!(fx.admissions(Some(id(ranged)), false).await, 1);
}

async fn verify_direct_range(
    fx: &Fixture,
    garage_http: &reqwest::Client,
    ranged: &SignedTransfer,
    data: &[u8],
) {
    // Transport destination changes for this direct loopback proof. The signed Host,
    // path, query and headers still go to Garage with no Checklist gateway.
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
}

async fn reject_bad_checksum(
    fx: &Fixture,
    gateway: &Gateway,
    garage_http: &reqwest::Client,
    issuer: &str,
    data: &[u8],
) {
    let bad = fx.put(issuer, data.len() as u64, hash(data)).await;
    let mut wrong = data.to_vec();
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

    let direct = fx.put(issuer, data.len() as u64, hash(data)).await;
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
}

async fn reject_excess_body(fx: &Fixture, gateway: &Gateway, issuer: &str) {
    let excess = fx.put(issuer, 3, hash(b"abc")).await;
    let mut wire = fx.raw(gateway).await;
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
}
