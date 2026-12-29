use super::{
    Browser, Fixture, LOGIN, ORIGIN, PROJECT, StatusCode, assert_status, media_reader, net, wire,
};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) async fn check(f: &Fixture, browser: &Browser<'_>, selector: &Value, lease: &Value) {
    refuse_mismatched_bindings(browser, selector, lease).await;
    let bad_session = browser
        .post(wire::AUTHORITY, &hold(selector, lease))
        .try_clone()
        .unwrap();
    assert_status(
        bad_session.header("x-checklist-web-session", "wrong"),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let mut aborted = open(browser, selector, lease).await;
    assert_eq!(aborted.chunk().await.unwrap().unwrap(), "ok\n");
    drop(aborted);
    let mut live = open(browser, selector, lease).await;
    assert_eq!(live.chunk().await.unwrap().unwrap(), "ok\n");
    let issuer = &browser.reader.credentials.issuer_id;
    sqlx::query(
        "UPDATE checklist.identity_token_families SET revoked_at=clock_timestamp()
         WHERE issuer_id=$1",
    )
    .bind(issuer)
    .execute(&f.pool)
    .await
    .unwrap();
    expect_end(live).await;
    assert_status(
        browser.post(wire::AUTHORITY, &hold(selector, lease)),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    assert_release(browser, selector, lease).await;
    check_other_revocations(f, browser.http, selector).await;
}

async fn check_other_revocations(f: &Fixture, http: &net::Http, selector: &Value) {
    for archive_project in [false, true] {
        let reader = media_reader(f).await;
        let browser = Browser {
            http,
            reader: &reader,
        };
        let lease = browser.lease(wire::ATTACHMENT, selector.clone()).await;
        let mut live = open(&browser, selector, &lease).await;
        assert_eq!(live.chunk().await.unwrap().unwrap(), "ok\n");
        if archive_project {
            sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
                .bind(PROJECT)
                .execute(&f.pool)
                .await
                .unwrap();
        } else {
            f.service
                .revoke_browser_reader(&f.operator, reader.revoke())
                .await
                .unwrap();
        }
        expect_end(live).await;
        assert_release(&browser, selector, &lease).await;
        if archive_project {
            sqlx::query("UPDATE checklist.projects SET archived=false WHERE id=$1")
                .bind(PROJECT)
                .execute(&f.pool)
                .await
                .unwrap();
        }
    }
}

async fn open(browser: &Browser<'_>, selector: &Value, lease: &Value) -> reqwest::Response {
    let response = browser
        .post(wire::AUTHORITY, &hold(selector, lease))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response
}

fn hold(selector: &Value, lease: &Value) -> Value {
    json!({
        "project_id":selector["project_id"],"hold_id":lease["hold_id"],
        "grant_id":lease["grant_id"],"object_id":lease["object_id"],
        "object_version":lease["object_version"],"sha256":lease["sha256"],
    })
}

async fn refuse_mismatched_bindings(browser: &Browser<'_>, selector: &Value, lease: &Value) {
    let other = browser.lease(wire::ATTACHMENT, selector.to_owned()).await;
    assert_ne!(other["grant_id"], lease["grant_id"]);
    for (field, value) in [
        ("grant_id", other["grant_id"].to_owned()),
        ("object_id", json!(uuid::Uuid::new_v4())),
        ("object_version", json!(2)),
        ("sha256", json!("a".repeat(64))),
    ] {
        let mut input = hold(selector, lease);
        input[field] = value;
        assert_status(browser.post(wire::AUTHORITY, &input), StatusCode::FORBIDDEN).await;
    }
}

async fn expect_end(response: reqwest::Response) {
    tokio::time::timeout(Duration::from_secs(3), drain_watch(response))
        .await
        .expect("watch closed on commit");
}

async fn drain_watch(mut response: reqwest::Response) {
    while let Some(chunk) = response.chunk().await.unwrap() {
        assert_eq!(chunk, "ok\n");
    }
}

async fn assert_release(browser: &Browser<'_>, selector: &Value, lease: &Value) {
    let payload = json!({
        "project_id":selector["project_id"], "hold_id":lease["hold_id"],
        "issuer_id":browser.reader.credentials.issuer_id,
    });
    let request = |secret: &str| {
        browser
            .http
            .gateway
            .post(format!("{}{}", browser.http.url, wire::RELEASE))
            .header("x-checklist-web-user", LOGIN)
            .header("x-checklist-web-origin", ORIGIN)
            .header("x-checklist-web-session", &browser.reader.session)
            .header(wire::RELEASE_SECRET, secret)
            .header("content-type", "application/json")
            .body(payload.to_string())
    };
    assert_status(request(&"A".repeat(43)), StatusCode::FORBIDDEN).await;
    let secret = lease["release_secret"].as_str().unwrap();
    for _ in 0..2 {
        let reply = net::body(request(secret)).await;
        assert_eq!(
            reply["data"],
            json!({"admissions_closed":true,"retention_active":true})
        );
    }
}
