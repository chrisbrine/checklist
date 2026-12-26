use super::fixtures::{Fixture, PROJECT};
use super::originals_seed::ObjectStub;
use super::seed;
use checklist_domain::media_authoring::sha256;
use checklist_object_operations::backend::BucketNames;
use checklist_store_media_authoring as media;
use checklist_transfer_edge::transfer_edge::{Authority, Edge};
use reqwest::Client;
use serde_json::{Value, json};
use sqlx::{ConnectOptions, PgConnection};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

const EDGE_HOST: &str = "checklist-objects.nalgrove.home.arpa";
const EDGE_ORIGIN: &str = "https://checklist-objects.nalgrove.home.arpa:9443";
const EDGE_ADDR: &str = "127.0.0.92:9443";
const DOCS: &str = include_str!("../../../../../deploy/nalgrove/README.md");

pub(super) struct HeldFixtures {
    pub active_obj: Uuid,
    pub active_hold: String,
    pub expired_obj: Uuid,
    pub expired_hold: String,
    pub unavail_obj: Uuid,
    pub unavail_hold: String,
    pub managed_obj: Uuid,
}

struct HeldSpec<'a> {
    hold_id: &'a str,
    att_id: &'a str,
    owner_ref: &'a str,
    name: &'a str,
    not_expired: bool,
    mark_removal: bool,
}

pub(super) struct EdgeBox {
    pub client: Client,
    task: JoinHandle<()>,
}

impl Drop for EdgeBox {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl EdgeBox {
    pub(super) async fn start(f: &Fixture, stub: &ObjectStub, origin_addr: SocketAddr) -> Self {
        let _ = stub;
        let edge_dsn = create_edge_role(f).await;
        let cert = rcgen::generate_simple_self_signed(vec![EDGE_HOST.to_owned()]).unwrap();
        let pem = cert.cert.pem();
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
            pem.as_bytes().to_vec(),
            cert.signing_key.serialize_pem().into_bytes(),
        )
        .await
        .unwrap();
        let identity = f.store.identity();
        let authority = Authority::connect(
            &edge_dsn,
            identity.server_id,
            identity.incarnation,
            None,
        )
        .await
        .unwrap();
        let buckets = BucketNames::new(seed::BUCKET, "checklist-exports").unwrap();
        let edge = Arc::new(
            Edge::new(
                authority,
                origin_addr,
                EDGE_ORIGIN,
                buckets,
                (*tls.get_inner()).clone(),
            )
            .unwrap(),
        );
        let listener = TcpListener::bind(EDGE_ADDR).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = spawn_edge_accept(listener, edge);
        let client = Client::builder()
            .no_proxy()
            .http1_only()
            .resolve(EDGE_HOST, addr)
            .tls_certs_only([reqwest::Certificate::from_pem(pem.as_bytes()).unwrap()])
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap();
        Self { client, task }
    }

    pub(super) async fn fetch_range(&self, lease: &Value) -> reqwest::Response {
        let mut req = self
            .client
            .get(lease["transfer"]["url"].as_str().unwrap());
        for (k, v) in lease["transfer"]["headers"].as_object().unwrap() {
            req = req.header(k, v.as_str().unwrap());
        }
        req.send().await.unwrap()
    }
}

fn spawn_edge_accept(listener: TcpListener, edge: Arc<Edge>) -> JoinHandle<()> {
    tokio::spawn(run_edge_accept(listener, edge))
}

async fn run_edge_accept(listener: TcpListener, edge: Arc<Edge>) {
    while let Ok((peer, _)) = listener.accept().await {
        let e = Arc::clone(&edge);
        tokio::spawn(async move { e.accept(peer) });
    }
}

async fn create_edge_role(f: &Fixture) -> String {
    let tag = Uuid::new_v4().simple().to_string();
    let edge = format!("cl893_edge_{tag}");
    let mut tx = f.pool.begin().await.unwrap();
    let run = |sql: String| sqlx::raw_sql(sqlx::AssertSqlSafe(sql));
    run(format!("CREATE ROLE {edge} LOGIN PASSWORD 'postgres'"))
        .execute(&mut *tx)
        .await
        .unwrap();
    const END: &str = "checklist.lock_portable_transfer(uuid, uuid, text, bigint) TO :\"edge\";";
    let (body, _) = DOCS
        .split_once("-- Admission, authority checks and retained object lookups.")
        .unwrap()
        .1
        .split_once(END)
        .unwrap();
    run(format!("GRANT USAGE ON SCHEMA checklist TO {edge}; {body}{END}").replace(":\"edge\"", &edge))
        .execute(&mut *tx)
        .await
        .unwrap();
    let delta = DOCS
        .split_once("**070215 grant delta** (objects profile)\n\n```sql\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    for stmt in delta.split(';').map(str::trim) {
        if stmt.starts_with("GRANT ") && stmt.contains(":\"edge\"") {
            let cleaned = stmt
                .replace(":\"api\", ", "")
                .replace(":\"recovery\", ", "")
                .replace(":\"edge\"", &edge);
            run(cleaned).execute(&mut *tx).await.unwrap();
        }
    }
    tx.commit().await.unwrap();
    let mut uri = f.pool.connect_options().to_url_lossy();
    uri.set_username(&edge).unwrap();
    uri.to_string()
}

pub(super) async fn seed_held_and_approval_round(f: &Fixture) -> HeldFixtures {
    let mut db = f.pool.begin().await.unwrap();
    let (def, ctx) = seed_approval_context(&mut db).await;
    let active_hold = "hold-active-secret-id-001".to_owned();
    let expired_hold = "hold-expired-secret-id-002".to_owned();
    let unavail_hold = "hold-unavail-secret-id-003".to_owned();
    let owner_ref = "storage-job-rw-1";
    let active_obj = insert_held_object(&mut db, HeldSpec {
        hold_id: &active_hold, att_id: "att-active", owner_ref, name: "held.png", not_expired: true, mark_removal: false,
    }).await;
    let expired_obj = insert_held_object(&mut db, HeldSpec {
        hold_id: &expired_hold, att_id: "att-expired", owner_ref, name: "expired.png", not_expired: false, mark_removal: false,
    }).await;
    let unavail_obj = insert_held_object(&mut db, HeldSpec {
        hold_id: &unavail_hold, att_id: "att-unavail", owner_ref, name: "unavail.png", not_expired: true, mark_removal: true,
    }).await;
    let managed_obj = seed::seed_object(&mut db, PROJECT, "t-rw", "managed.mp4", 1).await;
    seed_held_round_records(&mut db, &def, &ctx, managed_obj, (owner_ref, [&active_hold, &expired_hold, &unavail_hold])).await;
    db.commit().await.unwrap();
    HeldFixtures { active_obj, active_hold, expired_obj, expired_hold, unavail_obj, unavail_hold, managed_obj }
}

async fn seed_approval_context(db: &mut PgConnection) -> (media::Record, media::Record) {
    let (_, def) = seed::seed_type_and_def(
        db,
        PROJECT,
        "type-rw",
        "def-rw",
        "Rework Type",
        seed::default_schema("type-rw"),
    )
    .await;
    let approval = seed::rec(
        media::CONTEXT,
        "ctx-proj-app",
        json!({
            "kind": "project_approval",
            "signature": sha256(b"proj-app-sig"),
            "approved_context": {
                "brief": "Keep sprite proportions crisp",
                "brief_revision": 4,
                "pinned_decisions": [{
                    "id": "pin-secret-1",
                    "title": "Silhouette rule",
                    "body": "Strong outline contrast",
                    "origin": "human_ui",
                    "revision": 2,
                    "approved_by": "owner:secret-principal-999",
                    "approved_at": "2026-12-25T12:00:00Z",
                    "nested_private": {"secret_token": "PRIVATE-MARKER-XYZ"}
                }]
            }
        }),
    );
    seed::insert(db, &approval).await;
    let ctx = seed::rec(
        media::CONTEXT,
        "ctx-rw",
        json!({"round_id": "r-rw", "type_revision_id": "def-rw", "kind": "snapshot", "source_ids": ["ctx-proj-app"]}),
    );
    seed::insert(db, &ctx).await;
    (def, ctx)
}

async fn seed_held_round_records(
    db: &mut PgConnection,
    def: &media::Record,
    ctx: &media::Record,
    managed_obj: Uuid,
    (owner_ref, holds): (&str, [&String; 3]),
) {
    let cand = seed::candidate_record(
        PROJECT,
        "r-rw",
        "i-rw",
        "c-rw",
        json!([
            seed::slot_obj("take", managed_obj, 1),
            {"slot_id": "ref", "attachment_id": "att-active", "media_kind": "image"},
            {"slot_id": "notes", "attachment_id": "att-unavail", "media_kind": "image"}
        ]),
    );
    let (basis, b64) = seed::basis_pair("rw-basis");
    let target = seed::rec(
        media::TARGET,
        "t-rw",
        json!({
            "round_id": "r-rw", "item_id": "i-rw", "title": "Retained Item",
            "type_revision_id": "def-rw", "context_id": "ctx-rw", "publication_ready": true,
            "review_basis_signature": basis, "review_basis_base64": b64,
            "candidate_ids": ["c-rw"], "metadata": {},
            "attachment_owner_id": owner_ref, "attachment_reference_ids": holds
        }),
    );
    let item = seed::rec(
        media::ITEM,
        "i-rw",
        json!({"round_id": "r-rw", "state": "published", "title": "Retained Item", "order": 1, "last_decision_id": "d-rw"}),
    );
    let dec = seed::rec(
        "media_owner_decision",
        "d-rw",
        json!({"round_id": "r-rw", "item_id": "i-rw", "target_id": "t-rw", "disposition": "accepted", "winner_id": "c-rw", "review_basis_signature": basis}),
    );
    seed::insert(db, &cand).await;
    seed::insert(db, &target).await;
    seed::insert(db, &item).await;
    seed::insert(db, &dec).await;
    let mut round = seed::rec(
        media::ROUND,
        "r-rw",
        json!({"type_id": "type-rw", "type_revision_id": "def-rw", "context_id": "ctx-rw", "title": "Rework Round", "state": "closed"}),
    );
    let man = seed::seed_inline_manifest(db, &round, def, ctx, "man-rw", &[(&item, &target)]).await;
    round.body["manifest_id"] = json!(man.id());
    seed::insert(db, &round).await;
}

async fn insert_held_object(db: &mut PgConnection, spec: HeldSpec<'_>) -> Uuid {
    let oid = Uuid::new_v4();
    let key = format!("projects/{PROJECT}/shared/media/{oid}/v1/{}", spec.name);
    sqlx::query(
        "INSERT INTO checklist.objects
         (id,object_series_id,project_id,kind,revision,object_version,bucket,object_key,
          display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,$2,'media',1,1,$3,$4,$5,$6,sha256($7),'available',now(),now())",
    )
    .bind(oid).bind(PROJECT).bind(seed::BUCKET).bind(key).bind(spec.name)
    .bind(seed::CONTENT.len() as i64).bind(seed::CONTENT)
    .execute(&mut *db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.attachments (project_id,id,revision,name,mode,availability)
         VALUES ($1,$2,1,$3,'managed','available') ON CONFLICT (project_id,id) DO NOTHING",
    )
    .bind(PROJECT).bind(spec.att_id).bind(spec.name)
    .execute(&mut *db).await.unwrap();
    let expiry = if spec.not_expired { "now() + interval '1 day'" } else { "now() - interval '1 hour'" };
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO checklist.storage_holds
         (id,project_id,object_id,attachment_id,revision,owner_reference_id,kind,state,expires_at,details)
         VALUES ($1,$2,$3,$4,1,$5,'media_attachment','active',{expiry},'{{}}'::jsonb)"
    )))
    .bind(spec.hold_id).bind(PROJECT).bind(oid).bind(spec.att_id).bind(spec.owner_ref)
    .execute(&mut *db).await.unwrap();
    if spec.mark_removal {
        mark_object_removal(&mut *db, oid).await;
    }
    oid
}

async fn mark_object_removal(db: &mut PgConnection, oid: Uuid) {
    sqlx::query(
        "INSERT INTO checklist.object_removal_intents
         (id,object_id,live_revision,live_locator,trash_locator,state,admitted_at)
         VALUES ($1,$2,1,'{}'::jsonb,'{}'::jsonb,'admitted',now())",
    )
    .bind(Uuid::new_v4())
    .bind(oid)
    .execute(db)
    .await
    .unwrap();
}

pub(super) async fn seed_escape_heavy_item(f: &Fixture) -> usize {
    let mut db = f.pool.begin().await.unwrap();
    let (_, def) = seed::seed_type_and_def(&mut db, PROJECT, "type-esc", "def-esc", "Escape Type", seed::default_schema("type-esc")).await;
    let ctx = super::examples_seed::insert_snapshot_ctx(&mut db, "ctx-esc", "r-esc", def.id()).await;
    let chunk = "\n\"\x01é🚀";
    let mut big = String::with_capacity(262_144);
    while big.len() + chunk.len() <= 262_144 {
        big.push_str(chunk);
    }
    let raw_len = big.len();
    let mut cands = Vec::with_capacity(8);
    for c in 0..8 {
        let cid = format!("c-esc-{c}");
        seed::insert(&mut db, &seed::candidate_record(PROJECT, "r-esc", "i-esc", &cid, json!([{"slot_id": "notes", "text": big}]))).await;
        cands.push(cid);
    }
    let (basis, b64) = seed::basis_pair("esc-basis");
    let tgt = super::examples_seed::insert_fox_target(&mut db, ("t-esc", "r-esc", "i-esc", "Escaped Item"), (def.id(), ctx.id(), &basis, &b64), &cands).await;
    let item = seed::rec(media::ITEM, "i-esc", json!({"round_id": "r-esc", "state": "published", "title": "Escaped Item", "draft_target_id": "t-esc"}));
    seed::insert(&mut db, &item).await;
    let mut round = seed::rec(media::ROUND, "r-esc", json!({"type_id": "type-esc", "type_revision_id": def.id(), "context_id": ctx.id(), "title": "Escaped", "state": "open"}));
    let man = seed::seed_inline_manifest(&mut db, &round, &def, &ctx, "man-esc", &[(&item, &tgt)]).await;
    round.body["manifest_id"] = json!(man.id());
    seed::insert(&mut db, &round).await;
    db.commit().await.unwrap();
    raw_len
}
