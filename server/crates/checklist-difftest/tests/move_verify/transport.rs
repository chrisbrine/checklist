//! SQLx and Garage transport for the isolated Python verifier's fixture.
use futures_util::TryStreamExt;
use object_store::{ObjectStoreExt, aws::AmazonS3Builder, path::Path};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, postgres::PgConnectOptions};
use std::{
    env,
    io::{self, BufRead, Write},
};
use uuid::Uuid;

pub(super) struct GarageFixture {
    pub endpoint: String,
    pub access: String,
    pub secret: String,
    pub bucket: String,
}

impl GarageFixture {
    pub(super) fn from_gate(bucket: String) -> Self {
        let socket: std::net::SocketAddr =
            env::var("CHECKLIST_TEST_S3_ADDR").unwrap().parse().unwrap();
        assert!(socket.ip().is_loopback());
        Self {
            endpoint: format!("http://{socket}"),
            access: env::var("CHECKLIST_7AB_S3_ACCESS").unwrap(),
            secret: env::var("CHECKLIST_7AB_S3_SECRET").unwrap(),
            bucket,
        }
    }
}

#[tokio::test]
#[ignore = "invoked only by the isolated move fixture"]
async fn transport_child() {
    let mode = env::var("CHECKLIST_MOVE_FIXTURE_MODE").expect("fixture child mode");
    let mut db = connection().await;
    match mode.as_str() {
        "read" => read_snapshot(&mut db).await,
        "mutate" => mutate(&mut db).await,
        "garage" => garage(&mut db).await,
        _ => panic!("unknown move fixture child mode"),
    }
}

async fn connection() -> PgConnection {
    let base: PgConnectOptions = env::var("CHECKLIST_TEST_DATABASE_URL")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(base.get_host(), "127.0.0.1");
    assert_eq!(base.get_database(), Some("checklist_2b"));
    let database = env::var("CHECKLIST_MOVE_FIXTURE_DATABASE").unwrap();
    assert!(
        database
            .strip_prefix("move_")
            .is_some_and(|id| id.len() == 32 && Uuid::try_parse(id).is_ok())
    );
    PgConnection::connect_with(&base.database(&database))
        .await
        .unwrap()
}

async fn read_snapshot(db: &mut PgConnection) {
    sqlx::raw_sql(
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL statement_timeout='120s';
         SET LOCAL timezone='UTC'; SET LOCAL standard_conforming_strings=on; SET LOCAL search_path=pg_catalog;",
    ).execute(&mut *db).await.unwrap();
    let mut stdout = io::stdout().lock();
    for input in io::stdin().lock().lines() {
        let sql: String = serde_json::from_str(&input.unwrap()).unwrap();
        let query =
            format!("SELECT fixture_result.value::text FROM ({sql}) AS fixture_result(value)");
        let mut rows = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(query)).fetch(&mut *db);
        while let Some(row) = rows.try_next().await.unwrap() {
            writeln!(stdout, "MOVE_ROW {row}").unwrap();
        }
        writeln!(stdout, "MOVE_END").unwrap();
        stdout.flush().unwrap();
    }
}

async fn mutate(db: &mut PgConnection) {
    let mut sql = String::new();
    io::Read::read_to_string(&mut io::stdin(), &mut sql).unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(db)
        .await
        .unwrap();
}

async fn garage(db: &mut PgConnection) {
    let bucket = env::var("CHECKLIST_MOVE_FIXTURE_BUCKET").unwrap();
    assert!(
        bucket
            .strip_prefix("move-")
            .is_some_and(|id| id.len() == 32 && Uuid::try_parse(id).is_ok())
    );
    let request: Value = serde_json::from_reader(io::stdin().lock()).unwrap();
    let key = Path::parse(request["key"].as_str().unwrap()).unwrap();
    let body = request["put"].as_array();
    let scoped: bool = sqlx::query_scalar(
        "WITH destination AS (
             SELECT 'system/imports/'||target_incarnation||'/'||encode(manifest_digest,'hex')||'/' AS prefix
               FROM checklist.move_import WHERE bucket=$2
         )
         SELECT EXISTS (SELECT FROM destination WHERE
             (NOT $3 AND $1=prefix||'namespace') OR
             EXISTS (SELECT FROM checklist.move_import_objects o WHERE o.object_key=$1
                       AND (NOT $3 OR o.object_key=prefix||encode(o.digest,'hex'))))",
    )
    .bind(key.as_ref())
    .bind(&bucket)
    .bind(body.is_some())
    .fetch_one(&mut *db)
    .await
    .unwrap();
    assert!(
        scoped,
        "fixture Garage key is outside the admitted destination scope"
    );
    let profile = GarageFixture::from_gate(bucket);
    let _ = rustls::crypto::ring::default_provider().install_default();
    let store = AmazonS3Builder::new()
        .with_endpoint(profile.endpoint)
        .with_allow_http(true)
        .with_region("us-east-1")
        .with_bucket_name(profile.bucket)
        .with_access_key_id(profile.access)
        .with_secret_access_key(profile.secret)
        .build()
        .unwrap();
    if let Some(body) = body {
        let bytes: Vec<u8> = body
            .iter()
            .map(|byte| u8::try_from(byte.as_u64().unwrap()).unwrap())
            .collect();
        store.put(&key, bytes.into()).await.unwrap();
    } else {
        let result = store.get(&key).await.unwrap();
        let size = result.meta.size;
        let bytes = result.bytes().await.unwrap();
        println!(
            "MOVE_ROW {}",
            json!({"size": size, "bytes": bytes.as_ref()})
        );
    }
}
