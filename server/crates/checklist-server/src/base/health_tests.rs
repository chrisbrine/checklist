use super::*;
use axum::routing::get;
use checklist_store_core::{Identity, InitialMode};
use checklist_store_runtime::Store;
use object_store::aws::AmazonS3Builder;
use sqlx::postgres::PgPoolOptions;
use std::path::Path;
use tokio::net::TcpListener;

#[tokio::test]
async fn readiness_requires_current_writable_store_and_exits_on_quiescence() {
    let Some(path) = std::env::var_os("CHECKLIST_SERVER_BASE_PG_URL_FILE") else {
        eprintln!("2A readiness PostgreSQL test skipped; set CHECKLIST_SERVER_BASE_PG_URL_FILE");
        return;
    };
    let raw = super::super::settings::read_file(Path::new(&path), 4096, true).unwrap();
    let raw = std::str::from_utf8(&raw).unwrap().trim();
    let url = reqwest::Url::parse(raw).unwrap();
    assert!(url.host_str().is_some_and(|host| host == "127.0.0.1"));
    assert!(url.path().starts_with("/checklist_2a_"));
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(raw)
        .await
        .unwrap();

    let (bucket, s3_task) = object_fixture().await;

    let probes = Probes::new(pool.clone(), bucket, true);
    let operator = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/readyz", operator.local_addr().unwrap());
    let routes = probes.operator_routes();
    let operator_task = tokio::spawn(async move { axum::serve(operator, routes).await.unwrap() });
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let check = |status, reason| assert_health(&client, &url, status, reason);
    check(StatusCode::SERVICE_UNAVAILABLE, "startup_migration_pending").await;
    probes.finish_starting();
    check(
        StatusCode::SERVICE_UNAVAILABLE,
        "postgres_schema_not_current",
    )
    .await;

    initialize_store(&pool).await;
    check(StatusCode::OK, "ok").await;

    check_store_transitions(&pool, &client, &url).await;

    probes.start_quiescing();
    check(StatusCode::SERVICE_UNAVAILABLE, "quiescing").await;
    assert!(object_readiness(&probes.objects).await);
    operator_task.abort();
    s3_task.abort();
}

async fn s3_listing() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/xml")],
        "<ListBucketResult><Name>fixture-bucket</Name><Prefix>_checklist_readiness</Prefix><MaxKeys>1</MaxKeys><IsTruncated>false</IsTruncated></ListBucketResult>",
    )
}

async fn assert_health(client: &reqwest::Client, url: &str, expected: StatusCode, reason: &str) {
    let response = client.get(url).send().await.unwrap();
    assert_eq!(response.status(), expected);
    assert!(response.text().await.unwrap().contains(reason));
}

async fn object_fixture() -> (object_store::aws::AmazonS3, tokio::task::JoinHandle<()>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let s3_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s3_addr = s3_listener.local_addr().unwrap();
    let s3_task = tokio::spawn(async move {
        axum::serve(
            s3_listener,
            Router::new().route("/fixture-bucket", get(s3_listing)),
        )
        .await
        .unwrap();
    });
    let bucket = AmazonS3Builder::new()
        .with_endpoint(format!("http://{s3_addr}"))
        .with_allow_http(true)
        .with_region("us-east-1")
        .with_bucket_name("fixture-bucket")
        .with_access_key_id("fixture")
        .with_secret_access_key("fixture")
        .build()
        .unwrap();

    (bucket, s3_task)
}

async fn check_store_transitions(pool: &sqlx::PgPool, client: &reqwest::Client, url: &str) {
    let check = |status, reason| assert_health(client, url, status, reason);
    let (version, checksum): (i64, Vec<u8>) = sqlx::query_as(
        "SELECT version, checksum FROM _sqlx_migrations ORDER BY version DESC LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE _sqlx_migrations SET checksum = ''::bytea WHERE version = $1")
        .bind(version)
        .execute(pool)
        .await
        .unwrap();
    check(
        StatusCode::SERVICE_UNAVAILABLE,
        "postgres_schema_not_current",
    )
    .await;
    sqlx::query("UPDATE _sqlx_migrations SET checksum = $1 WHERE version = $2")
        .bind(checksum)
        .bind(version)
        .execute(pool)
        .await
        .unwrap();

    sqlx::query("SET default_transaction_read_only = on")
        .execute(pool)
        .await
        .unwrap();
    check(StatusCode::SERVICE_UNAVAILABLE, "postgres_read_only").await;
    sqlx::query("SET default_transaction_read_only = off")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.installation SET admission_mode = 'read_only'")
        .execute(pool)
        .await
        .unwrap();
    check(StatusCode::SERVICE_UNAVAILABLE, "postgres_read_only").await;
    sqlx::query("UPDATE checklist.installation SET admission_mode = 'writable'")
        .execute(pool)
        .await
        .unwrap();
    check(StatusCode::OK, "ok").await;
}

async fn initialize_store(pool: &sqlx::PgPool) {
    Store::migrate(pool, checklist_store_migrations::migrator())
        .await
        .unwrap();
    Store::initialize(
        pool,
        Identity {
            server_id: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
            incarnation: "00000000-0000-4000-8000-000000000002".parse().unwrap(),
        },
        InitialMode::Writable,
    )
    .await
    .unwrap();
}
