use super::fixtures::{Fixture, PROJECT};
use super::seed;
use checklist_api_registry::registry::ObjectServices;
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    s3,
    versions::Objects,
};
use checklist_store_media_authoring as media;
use serde_json::json;
use sqlx::PgConnection;
use std::sync::Arc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use uuid::Uuid;

const ORIGIN_URL: &str = "https://checklist-objects.nalgrove.home.arpa:9443";

pub(super) struct ObjectStub {
    addr: std::net::SocketAddr,
    task: JoinHandle<()>,
}

impl Drop for ObjectStub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ObjectStub {
    pub(super) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(accept_loop(listener));
        Self { addr, task }
    }

    pub(super) fn addr(&self) -> std::net::SocketAddr {
        self.addr
    }

    pub(super) fn services(&self, f: &Fixture) -> ObjectServices {
        let url = format!("http://{}", self.addr);
        let buckets = BucketNames::new(seed::BUCKET, "checklist-exports").unwrap();
        let maintenance = Maintenance::new(
            MaintenanceEndpoint {
                url: &url,
                region: "us-east-1",
                key: "k",
                secret: "s",
                ca: None,
            },
            buckets.clone(),
            f.pool.clone(),
        )
        .unwrap();
        let signer = Signer::new(ORIGIN_URL, "us-east-1", "k", "s", buckets.clone()).unwrap();
        let bucket = s3::connect(&url, "us-east-1", seed::BUCKET, "k", "s").unwrap();
        let objects = Objects::new(buckets.clone(), maintenance.clone(), Some(signer.clone()));
        let maintenance = Arc::new(maintenance);
        let media = checklist_store_media_service::media_intake::MediaObjects::new(
            maintenance.clone(),
            bucket,
            buckets,
            Some(signer),
        );
        ObjectServices {
            objects: Arc::new(objects),
            maintenance,
            media: Arc::new(media),
        }
    }
}

async fn accept_loop(listener: TcpListener) {
    while let Ok((socket, _)) = listener.accept().await {
        tokio::spawn(serve_stub(socket));
    }
}

async fn serve_stub(mut socket: TcpStream) {
    let mut req = Vec::new();
    let mut buf = [0u8; 2048];
    while !req.ends_with(b"\r\n\r\n") {
        let Ok(n @ 1..) = socket.read(&mut buf).await else {
            return;
        };
        req.extend_from_slice(&buf[..n]);
    }
    let text = String::from_utf8_lossy(&req).to_ascii_lowercase();
    let (status, range_hdr, bytes) =
        match text.lines().find_map(|l| l.strip_prefix("range: bytes=")) {
            Some(r) => {
                let (a, b) = r.split_once('-').unwrap();
                let (s, e): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
                (
                    "206 Partial Content",
                    format!("Content-Range: bytes {s}-{e}/{}\r\n", seed::CONTENT.len()),
                    &seed::CONTENT[s..=e],
                )
            }
            None => ("200 OK", String::new(), seed::CONTENT),
        };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{range_hdr}Content-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.write_all(bytes).await;
}

pub(super) struct PictureIds {
    pub open_decided: Uuid,
    pub closed: Uuid,
    pub canceled: Uuid,
    pub archived: Uuid,
    pub historical: Uuid,
    pub deleted_item: Uuid,
    pub deleting_round: Uuid,
    pub unready_draft: Uuid,
}

struct RoundItemSeed<'a> {
    round: &'a str,
    state: &'a str,
    item: &'a str,
    target: &'a str,
    publish: bool,
    ready: bool,
    item_state: Option<&'a str>,
}

async fn seed_case(
    db: &mut PgConnection,
    def: &media::Record,
    ids: (&str, &str, &str, &str),
    flags: (bool, bool, Option<&str>),
) -> Uuid {
    seed_item(
        db,
        def,
        RoundItemSeed {
            round: ids.0,
            state: ids.1,
            item: ids.2,
            target: ids.3,
            publish: flags.0,
            ready: flags.1,
            item_state: flags.2,
        },
    )
    .await
}

pub(super) async fn seed_picture_states(f: &Fixture) -> PictureIds {
    let mut db = f.pool.begin().await.unwrap();
    let (_, def) = seed::seed_type_and_def(
        &mut db,
        PROJECT,
        "type-pic",
        "def-pic",
        "Pic Type",
        seed::default_schema("type-pic"),
    )
    .await;
    let open_decided = seed_case(&mut db, &def, ("r-open", "open", "i-open", "t-open"), (true, true, None)).await;
    let historical = seed_historical_target(&mut db).await;
    let closed = seed_case(&mut db, &def, ("r-closed", "closed", "i-closed", "t-closed"), (true, true, None)).await;
    let canceled = seed_case(&mut db, &def, ("r-canc", "canceled", "i-canc", "t-canc"), (false, true, None)).await;
    let archived = seed_case(&mut db, &def, ("r-arch", "archived", "i-arch", "t-arch"), (true, true, None)).await;
    let deleted_item = seed_case(&mut db, &def, ("r-del-i", "open", "i-del", "t-del"), (true, true, Some("deleted"))).await;
    let deleting_round = seed_case(&mut db, &def, ("r-deling", "deleting", "i-deling", "t-deling"), (false, true, None)).await;
    let unready_draft = seed_case(&mut db, &def, ("r-unready", "draft", "i-unready", "t-unready"), (false, false, None)).await;
    db.commit().await.unwrap();
    PictureIds {
        open_decided,
        closed,
        canceled,
        archived,
        historical,
        deleted_item,
        deleting_round,
        unready_draft,
    }
}

async fn seed_historical_target(db: &mut PgConnection) -> Uuid {
    let oid = seed::seed_object(db, PROJECT, "t-hist", "hist.mp4", 1).await;
    let (basis, b64) = seed::basis_pair("pic-r-open");
    let cand = seed::candidate_record(
        PROJECT,
        "r-open",
        "i-open",
        "c-hist",
        json!([seed::slot_obj("take", oid, 1)]),
    );
    let tgt = seed::rec(
        media::TARGET,
        "t-hist",
        json!({
            "round_id": "r-open", "item_id": "i-open", "title": "Historical", "type_revision_id": "def-pic",
            "context_id": "ctx-r-open", "publication_ready": true, "review_basis_signature": basis,
            "review_basis_base64": b64, "candidate_ids": ["c-hist"], "metadata": {}
        }),
    );
    seed::insert(db, &cand).await;
    seed::insert(db, &tgt).await;
    oid
}

async fn seed_item(db: &mut PgConnection, def: &media::Record, spec: RoundItemSeed<'_>) -> Uuid {
    let ctx_id = format!("ctx-{}", spec.round);
    let ctx = seed::rec(
        media::CONTEXT,
        &ctx_id,
        json!({"round_id": spec.round, "type_revision_id": "def-pic", "kind": "snapshot", "source_ids": []}),
    );
    seed::insert(db, &ctx).await;
    let oid = seed::seed_object(db, PROJECT, spec.target, "take.mp4", 1).await;
    let cid = format!("c-{}", spec.target);
    let cand = seed::candidate_record(
        PROJECT,
        spec.round,
        spec.item,
        &cid,
        json!([seed::slot_obj("take", oid, 1)]),
    );
    let (basis, b64) = seed::basis_pair(&format!("pic-{}", spec.round));
    let dec_id = format!("dec-{}", spec.item);
    let target = seed::rec(
        media::TARGET,
        spec.target,
        json!({
            "round_id": spec.round, "item_id": spec.item, "title": "Take", "type_revision_id": "def-pic",
            "context_id": ctx_id, "publication_ready": spec.ready, "review_basis_signature": basis,
            "review_basis_base64": b64, "candidate_ids": [cid], "metadata": {}
        }),
    );
    let mut item_json = json!({
        "round_id": spec.round, "title": "Item", "draft_target_id": spec.target,
        "state": spec.item_state.unwrap_or(if spec.publish { "published" } else { "draft" })
    });
    if spec.publish {
        item_json["last_decision_id"] = json!(dec_id);
    }
    let item = seed::rec(media::ITEM, spec.item, item_json);
    seed::insert(db, &cand).await;
    seed::insert(db, &target).await;
    seed::insert(db, &item).await;
    publish_or_insert_round(
        db,
        def,
        &ctx,
        &spec,
        (&item, &target, &cid, &basis, &dec_id),
    )
    .await;
    oid
}

async fn publish_or_insert_round(
    db: &mut PgConnection,
    def: &media::Record,
    ctx: &media::Record,
    spec: &RoundItemSeed<'_>,
    (item, target, cid, basis, dec_id): (&media::Record, &media::Record, &str, &str, &str),
) {
    let mut round = seed::rec(
        media::ROUND,
        spec.round,
        json!({"type_id": "type-pic", "type_revision_id": "def-pic", "context_id": ctx.id(), "title": spec.round, "state": spec.state}),
    );
    if spec.publish {
        let man = seed::seed_inline_manifest(
            db,
            &round,
            def,
            ctx,
            &format!("man-{}", spec.round),
            &[(item, target)],
        )
        .await;
        round.body["manifest_id"] = json!(man.id());
        let dec = seed::rec(
            "media_owner_decision",
            dec_id,
            json!({"round_id": spec.round, "item_id": spec.item, "target_id": spec.target, "disposition": "accepted", "winner_id": cid, "review_basis_signature": basis}),
        );
        seed::insert(db, &dec).await;
    }
    seed::insert(db, &round).await;
}
