use super::*;

pub(super) struct Server(pub(super) String, JoinHandle<()>);

impl Server {
    pub(super) async fn listen(router: Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        Self(
            origin,
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() }),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.1.abort();
    }
}

pub(super) struct Harness {
    pub(super) db: Fixture,
    pub(super) winner: Uuid,
    pub(super) loser: Uuid,
    pub(super) content: Arc<Bytes>,
    pub(super) routes: Server,
    _storage: Server,
    pub(super) client: reqwest::Client,
}

impl Harness {
    pub(super) async fn new() -> Self {
        let db = Fixture::new().await;
        let [winner, loser] = [Uuid::new_v4(), Uuid::new_v4()];
        seed(&db.pool, winner, loser).await;
        let content = Arc::new(Bytes::default());
        let storage = Server::listen(
            Router::new()
                .route(&format!("/{BUCKET}/{}", key(winner)), get(get_object))
                .with_state(content.clone()),
        )
        .await;
        let service = MediaIntake::new(
            db.service.clone(),
            db.store.clone(),
            RECOVERY_TEST_KEY,
            1,
            Some(objects(&db, &storage.0)),
        );
        let routes = Server::listen(checklist_api::media_intake::router(service, |_, body| {
            axum::Json(body).into_response()
        }))
        .await;
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            db,
            winner,
            loser,
            content,
            routes,
            _storage: storage,
            client,
        }
    }

    pub(super) fn arguments(&self) -> Value {
        json!({"project_id":PROJECT,"round_id":"display","target_id":TARGET,
            "decision_id":DECISION,"reference_id":self.winner,"seconds":15})
    }

    pub(super) async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        let response = self
            .client
            .post(format!("{}{path}", self.routes.0))
            .bearer_auth(&self.db.owner.access_token)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.headers()[axum::http::header::CACHE_CONTROL],
            "no-store"
        );
        (
            response.status(),
            serde_json::from_slice(&response.bytes().await.unwrap()).unwrap(),
        )
    }
}

fn objects(db: &Fixture, endpoint: &str) -> Arc<MediaObjects> {
    let buckets = BucketNames::new(BUCKET, "fixture-exports").unwrap();
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: endpoint,
            region: "us-east-1",
            key: "fixture",
            secret: "fixture",
            ca: None,
        },
        buckets.clone(),
        db.pool.clone(),
    )
    .unwrap();
    let bucket = checklist_object_operations::s3::connect(
        endpoint,
        "us-east-1",
        BUCKET,
        "fixture",
        "fixture",
    )
    .unwrap();
    let signer = Signer::new(ORIGIN, "us-east-1", "fixture", "fixture", buckets.clone()).unwrap();
    Arc::new(MediaObjects::new(
        Arc::new(maintenance),
        bucket,
        buckets,
        Some(signer),
    ))
}

async fn seed(pool: &PgPool, winner: Uuid, loser: Uuid) {
    let mut db = pool.begin().await.unwrap();
    let mut source = record(
        media::ROUND,
        "source",
        json!({"type_id":"type","state":"open"}),
    );
    let display = record(
        media::ROUND,
        "display",
        json!({"type_id":"type","state":"draft"}),
    );
    let (media_type, definition, context) = comparison_type();
    let item = record(
        media::ITEM,
        "item",
        json!({"round_id":"source","state":"published","last_decision_id":DECISION}),
    );
    let basis = sha256(b"exact-basis");
    let target = record(
        media::TARGET,
        TARGET,
        json!({
            "round_id":"source","item_id":"item","title":"Published comparison","type_revision_id":"type-v1",
            "context_id":"context","publication_ready":true,"review_basis_signature":basis,
            "review_basis_base64":"ZXhhY3QtYmFzaXM=","candidate_ids":["winner","loser"]
        }),
    );
    let body = build_manifest(&source, &definition, &context, &[(&item, &target)]).unwrap();
    let manifest = record(media::MANIFEST, "manifest", body);
    source.body["manifest_id"] = json!(manifest.id());
    let decision = record(
        "media_owner_decision",
        DECISION,
        json!({
            "round_id":"source","item_id":"item","target_id":TARGET,"disposition":"accepted","winner_id":"winner",
            "manifest_id":manifest.id(),"manifest_digest":manifest.body["digest"],"review_basis_signature":basis
        }),
    );
    for row in [
        &media_type,
        &definition,
        &source,
        &display,
        &context,
        &item,
        &target,
        &manifest,
        &decision,
    ] {
        media::insert_record(&mut db, row, None).await.unwrap();
    }
    for (name, id) in [("winner", winner), ("loser", loser)] {
        seed_original(&mut db, name, id).await;
    }
    db.commit().await.unwrap();
}

fn comparison_type() -> (Record, Record, Record) {
    let media_type = record(
        media::TYPE,
        "type",
        json!({"state":"enabled","adopted_revision_id":"type-v1"}),
    );
    let definition = record(media::DEFINITION, "type-v1", json!({"type_id":"type"}));
    let context = record(
        media::CONTEXT,
        "context",
        json!({"round_id":"source","type_revision_id":"type-v1"}),
    );
    (media_type, definition, context)
}

fn record(family: &'static str, id: &str, mut body: Value) -> Record {
    for (field, value) in [
        ("id", json!(id)),
        ("project_id", json!(PROJECT)),
        ("revision", json!(1)),
        ("origin", json!("human_ui")),
        ("author_session_id", json!("human")),
        ("created_at", json!("2026-12-07T00:00:00Z")),
    ] {
        body[field] = value;
    }
    Record { family, body }
}

async fn seed_original(db: &mut PgConnection, name: &str, id: Uuid) {
    let candidate = record(
        media::CANDIDATE,
        name,
        json!({
            "round_id":"source","item_id":"item","slots":[{
                "slot_id":"original","object_id":id,"object_version":3,
                "size":CONTENT.len(),"sha256":sha256(CONTENT)
            }]
        }),
    );
    media::insert_record(db, &candidate, None).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
         bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,$2,'media',1,3,$3,$4,$5,$6,sha256($7),'available',now(),now())",
    )
    .bind(id)
    .bind(PROJECT)
    .bind(BUCKET)
    .bind(key(id))
    .bind(name)
    .bind(CONTENT.len() as i64)
    .bind(CONTENT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,active)
         VALUES($1,'media_item_target',$2,'original',$3,true)",
    )
    .bind(id)
    .bind(TARGET)
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
}

pub(super) fn key(id: Uuid) -> String {
    format!("projects/{PROJECT}/shared/media/{id}/v3/example.txt")
}
