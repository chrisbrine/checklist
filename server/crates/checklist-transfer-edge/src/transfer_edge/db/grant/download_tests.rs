use super::*;
use crate::{
    backend::{AgentScope, BrowserScope, BucketNames, Locator, ReadRange, Signer, SignedTransfer, Transfer},
    transfer_edge::{Authority, Request, db::Admission},
};
use ring::digest;
use serde_json::json;
use sqlx::{
    Connection, PgConnection, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{path::Path, str::FromStr, time::Duration};

#[path = "download_tests_scopes.rs"]
mod scopes;

const HOST: &str = "objects.test";
const ORIGIN: &str = "https://objects.test";
const REGION: &str = "us-east-1";
const MANAGED: &str = "checklist-managed";
const EXPORTS: &str = "checklist-exports";
const KEY: &str = "GK00000000000000000000002c";
const SECRET: &str = "000000000000000000000000000000000000000000000000000000000000002c";

fn sha256(bytes: &[u8]) -> [u8; 32] {
    digest::digest(&digest::SHA256, bytes).as_ref().try_into().unwrap()
}

fn hex_sha256(bytes: &[u8]) -> String {
    sha256(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

struct DbFixture {
    pool: PgPool,
    server_id: Uuid,
    incarnation: Uuid,
    project: String,
    signer: Signer,
    buckets: BucketNames,
    authority: Authority,
}

struct GrantSeed<'a> {
    issuer: &'a str,
    object_id: Uuid,
    locator: &'a Locator,
    body_len: u64,
    range: Option<ReadRange>,
    hold_id: &'a str,
    agent_scope: Option<AgentScope>,
    browser_scope: Option<BrowserScope>,
    portable_export: Option<(Uuid, [u8; 32], [u8; 32])>,
}

impl<'a> GrantSeed<'a> {
    fn base(issuer: &'a str, object_id: Uuid, locator: &'a Locator, body_len: u64, hold_id: &'a str) -> Self {
        Self {
            issuer, object_id, locator, body_len, hold_id,
            range: None, agent_scope: None, browser_scope: None, portable_export: None,
        }
    }
}

impl DbFixture {
    async fn new(base_url: &str) -> Self {
        let base = PgConnectOptions::from_str(base_url).unwrap();
        let mut ctrl = PgConnection::connect_with(&base).await.unwrap();
        let db = format!("cl995_edge_{}", Uuid::new_v4().simple());
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db}")))
            .execute(&mut ctrl).await.unwrap();
        let _ = ctrl.close().await;
        let mut url = reqwest::Url::parse(base_url).unwrap();
        url.set_path(&db);
        let url = url.to_string();
        let pool = PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        apply_migrations(&pool).await;
        let (server_id, incarnation, project) = seed_installation_and_project(&pool).await;
        let buckets = BucketNames::new(MANAGED, EXPORTS).unwrap();
        let signer = Signer::new(ORIGIN, REGION, KEY, SECRET, buckets.clone()).unwrap();
        let authority = Authority::connect(&url, server_id, incarnation, None).await.unwrap();
        Self { pool, server_id, incarnation, project, signer, buckets, authority }
    }

    async fn check_lock_read(&self, grant: &Grant, admission: Uuid) -> Result<(), Error> {
        let mut tx = self.pool.begin_with("BEGIN READ WRITE").await.unwrap();
        let res = grant.lock_read(&mut tx, self.server_id, self.incarnation, admission).await;
        if res.is_ok() {
            let sync_mode: String = sqlx::query_scalar("SHOW synchronous_commit")
                .fetch_one(&mut *tx).await.unwrap();
            assert_eq!(sync_mode, "off");
        }
        tx.commit().await.unwrap();
        res
    }

    async fn assert_forbidden(&self, adm: &Admission) {
        assert_eq!(self.check_lock_read(&adm.grant, adm.id).await, Err(Error::Forbidden));
    }

    async fn admit_and_check(&self, seed: GrantSeed<'_>) -> Admission {
        let range_hdr = seed.range.map(ReadRange::header);
        let signed = seed_get_grant(self, seed).await;
        let adm = self.admit_signed(&signed, range_hdr).await;
        self.check_lock_read(&adm.grant, adm.id).await.unwrap();
        adm
    }

    async fn owner(&self) -> String {
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at) VALUES($1,$1,'owner_device',1,clock_timestamp())")
            .bind(&id).execute(&self.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities) VALUES($1,$2,1,'{}')")
            .bind(&self.project).bind(&id).execute(&self.pool).await.unwrap();
        id
    }

    async fn managed_object(&self, kind: &str, body: &[u8]) -> (Uuid, Locator) {
        let id = Uuid::new_v4();
        let key = format!("projects/{}/shared/{kind}/{id}/v1/data.bin", self.project);
        sqlx::query(
            "INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
              bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$1,$2,$3,1,1,$4,$5,'data.bin',$6,$7,'available',clock_timestamp(),clock_timestamp())",
        )
        .bind(id).bind(&self.project).bind(kind).bind(MANAGED).bind(&key)
        .bind(body.len() as i64).bind(sha256(body).as_slice())
        .execute(&self.pool).await.unwrap();
        (id, Locator::new(MANAGED, &key).unwrap())
    }

    async fn admit_signed(&self, signed: &SignedTransfer, range_header: Option<String>) -> Admission {
        let range = range_header.map(|value| format!("Range: {value}\r\n")).unwrap_or_default();
        let grant_hdr = signed.headers.get("x-checklist-grant").unwrap().to_str().unwrap();
        let raw = format!(
            "GET {}?{} HTTP/1.1\r\nHost: {HOST}\r\nx-checklist-grant: {grant_hdr}\r\nConnection: close\r\n{range}\r\n",
            signed.url.path(), signed.url.query().unwrap(),
        );
        let req = Request::parse(raw.as_bytes(), HOST).unwrap();
        self.authority.admit(&req, &self.buckets).await.unwrap()
    }
}

async fn seed_installation_and_project(pool: &PgPool) -> (Uuid, Uuid, String) {
    let (server_id, incarnation) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO checklist.installation(server_id,incarnation,admission_mode) VALUES($1,$2,'writable')")
        .bind(server_id).bind(incarnation).execute(pool).await.unwrap();
    let project = format!("proj-{}", Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,policy_revision,
          taxonomy_revision,settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
         VALUES($1,1,'Edge','ED','owner_only',1,1,1,1,30,1,1,1)",
    )
    .bind(&project).execute(pool).await.unwrap();
    (server_id, incarnation, project)
}

async fn apply_migrations(pool: &PgPool) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../checklist-store-core/migrations");
    let mut entries: Vec<_> = std::fs::read_dir(&dir).expect("migrations directory")
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().and_then(|s| s.to_str()) == Some("sql"))
        .collect();
    entries.sort();
    let mut tx = pool.begin().await.unwrap();
    for path in entries {
        let sql = std::fs::read_to_string(&path).unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&mut *tx).await
            .unwrap_or_else(|err| panic!("migration {} failed: {err}", path.display()));
    }
    tx.commit().await.unwrap();
}

async fn seed_get_grant(fx: &DbFixture, seed: GrantSeed<'_>) -> SignedTransfer {
    let id = Uuid::new_v4();
    let mut signed = fx.signer
        .sign(id, 1, seed.locator.clone(), Transfer::Get { range: seed.range }, Duration::from_secs(120))
        .await.unwrap();
    signed.binding.agent_scope = seed.agent_scope;
    signed.binding.browser_scope = seed.browser_scope;
    let expected = seed.range.map_or(seed.body_len, |r| r.end() - r.start() + 1) as i64;
    let (export_id, manifest_sha, obj_sha, obj_ver) = match seed.portable_export {
        Some((e, m, o)) => (Some(e), Some(m.to_vec()), Some(o.to_vec()), Some(1i64)),
        None => (None, None, None, None),
    };
    sqlx::query(
        "WITH t AS (SELECT clock_timestamp() AS now)
         INSERT INTO checklist.transfer_grants(
             id,object_id,method,source_scope,generation,locator,expected_bytes,range_from,range_to,
             hold_id,upload_id,created_at,expires_at,issuer_id,issuer_generation,portable_export_id,
             portable_manifest_digest,portable_object_sha256,portable_object_version)
         SELECT $1,$2,'GET',$3,1,$4,$5,$6,$7,$8,NULL,now,now+interval '2 minutes',
                $9,1,$10,$11,$12,$13 FROM t",
    )
    .bind(id).bind(seed.object_id).bind(sha256(b"scope").as_slice())
    .bind(serde_json::to_value(&signed.binding).unwrap()).bind(expected)
    .bind(seed.range.map(|r| r.start() as i64)).bind(seed.range.map(|r| r.end() as i64))
    .bind(seed.hold_id).bind(seed.issuer).bind(export_id).bind(manifest_sha).bind(obj_sha).bind(obj_ver)
    .execute(&fx.pool).await.unwrap();
    signed
}

async fn insert_hold(
    fx: &DbFixture, project: Option<&str>, object: Uuid, kind: &str,
    owner_ref: Option<&str>, details: serde_json::Value,
) -> String {
    let hold = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.storage_holds(id,project_id,object_id,revision,kind,state,expires_at,owner_reference_id,details)
         VALUES($1,$2,$3,1,$4,'active',clock_timestamp()+interval '1 hour',$5,$6)",
    )
    .bind(&hold).bind(project).bind(object).bind(kind).bind(owner_ref).bind(details)
    .execute(&fx.pool).await.unwrap();
    hold
}

async fn verify_owner_and_invariants(fx: &DbFixture) {
    let owner = fx.owner().await;
    let body = b"0123456789abcdef";
    let (object_id, locator) = fx.managed_object("file", body).await;
    let range = ReadRange::new(2, 7).unwrap();
    let hold = insert_hold(fx, Some(&fx.project), object_id, "transfer", None, json!({})).await;
    let mut seed = GrantSeed::base(&owner, object_id, &locator, body.len() as u64, &hold);
    seed.range = Some(range);
    let adm = fx.admit_and_check(seed).await;
    fx.authority.recheck(&adm, || Ok(())).await.unwrap();
    verify_removal_hold_and_version_fences(fx, &adm, object_id, &hold).await;
    verify_grant_and_admission_end_fences(fx, &adm, &owner).await;
}

async fn verify_removal_hold_and_version_fences(fx: &DbFixture, adm: &Admission, object_id: Uuid, hold: &str) {
    let intent_id = Uuid::new_v4();
    sqlx::query("INSERT INTO checklist.object_removal_intents(id,object_id,live_revision,live_locator,trash_locator,state,admitted_at) VALUES($1,$2,1,'{}','{}','admitted',clock_timestamp())")
        .bind(intent_id).bind(object_id).execute(&fx.pool).await.unwrap();
    fx.assert_forbidden(adm).await;
    sqlx::query("DELETE FROM checklist.object_removal_intents WHERE id=$1")
        .bind(intent_id).execute(&fx.pool).await.unwrap();

    sqlx::query("UPDATE checklist.storage_holds SET state='released' WHERE id=$1")
        .bind(hold).execute(&fx.pool).await.unwrap();
    fx.assert_forbidden(adm).await;
    sqlx::query("UPDATE checklist.storage_holds SET state='active' WHERE id=$1")
        .bind(hold).execute(&fx.pool).await.unwrap();

    sqlx::query("UPDATE checklist.objects SET object_version=2 WHERE id=$1")
        .bind(object_id).execute(&fx.pool).await.unwrap();
    fx.assert_forbidden(adm).await;
    sqlx::query("UPDATE checklist.objects SET object_version=1 WHERE id=$1")
        .bind(object_id).execute(&fx.pool).await.unwrap();
}

async fn verify_grant_and_admission_end_fences(fx: &DbFixture, adm: &Admission, owner: &str) {
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(&fx.project).bind(owner).execute(&fx.pool).await.unwrap();
    fx.assert_forbidden(adm).await;
    fx.authority.end(adm).await.unwrap();
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=NULL WHERE project_id=$1 AND issuer_id=$2")
        .bind(&fx.project).bind(owner).execute(&fx.pool).await.unwrap();
    fx.assert_forbidden(adm).await;
}

#[tokio::test]
async fn consolidated_download_recheck_enforces_all_invariants_with_async_commit() {
    let Ok(base_url) = std::env::var("CHECKLIST_TEST_DATABASE_URL").or_else(|_| std::env::var("DATABASE_URL")) else {
        eprintln!("download_tests skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    };
    assert_eq!(PgConnectOptions::from_str(&base_url).unwrap().get_host(), "127.0.0.1");
    let fx = DbFixture::new(&base_url).await;
    verify_owner_and_invariants(&fx).await;
    scopes::verify_project_icon_hold_and_ref(&fx).await;
    scopes::verify_browser_read_cte(&fx).await;
    scopes::verify_portable_export_cte(&fx).await;
    scopes::verify_agent_read_cte(&fx).await;
}
