use super::*;

impl Harness {
    pub(super) fn request(
        &self,
        leaf: &str,
        project: &str,
        actor: &Credentials,
    ) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}/v1/projects/{project}/{leaf}", self.endpoint))
            .bearer_auth(&actor.access_token)
            .header("content-type", "application/json")
    }

    pub(super) async fn fill_capture_quota(&self) -> (Value, Reservation) {
        let mut input = json!({
            "kind":"source_capture","name":"source.archive","task_id":"upload-ticket",
            "size":1_u64 << 30,"sha256":Digest::hash(b"capture")
        });
        let abandoned = self.reserve_owner_with(&input).await;
        for name in ["other1.archive", "other2.archive", "other3.archive"] {
            input["name"] = json!(name);
            self.reserve_owner_with(&input).await;
        }
        input["name"] = json!("source.archive");
        (input, abandoned)
    }

    pub(super) async fn reserve_owner(&self) -> Reservation {
        self.reserve_owner_with(&reserve_args()).await
    }

    pub(super) async fn reserve_owner_with(&self, args: &Value) -> Reservation {
        let (command, reply) = self.owner_reservation(args).await;
        Reservation::read(&command, reply)
    }

    pub(super) async fn assert_capture_at_quota(&self, args: &Value) {
        let (_, reply) = self.owner_reservation(args).await;
        assert_eq!(reply.1["error"]["code"], "UPLOAD_QUOTA_EXCEEDED");
        refused(reply, StatusCode::CONFLICT);
    }

    pub(super) async fn owner_reservation(&self, args: &Value) -> (String, (StatusCode, Value)) {
        let signed = sign_command(&self.fixture, "upload_reserve", Some(PROJECT), args).await;
        let command_id = signed.mutation().command_id.to_owned();
        let request = checklist_difftest_support::identity::apply_signed_headers(
            self.request("uploads", PROJECT, &self.fixture.owner),
            &signed,
        );
        (command_id, send(request, args).await)
    }

    pub(super) async fn reissue(
        &self,
        project: &str,
        upload: Uuid,
        selector: &Value,
        actor: &Credentials,
    ) -> (StatusCode, Value) {
        send(
            self.request(&format!("uploads/{upload}/reissue"), project, actor),
            selector,
        )
        .await
    }

    pub(super) async fn refused_without_new_grant(
        &self,
        reservation: &Reservation,
        status: StatusCode,
        code: &str,
    ) {
        let upload = reservation.upload();
        let earlier = self.grants(upload).await;
        let reply = self
            .reissue(PROJECT, upload, &reservation.selector, &self.fixture.owner)
            .await;
        assert_eq!(reply.1["error"]["code"], code);
        refused(reply, status);
        assert_eq!(self.grants(upload).await, earlier);
    }

    pub(super) async fn seed_ticket(&self) {
        let mut db = self.fixture.pool.begin().await.unwrap();
        for statement in [
            "INSERT INTO checklist.epics(project_id,id,key,revision,name)
             VALUES($1,'upload-epic','UPLOAD-E1',1,'Media uploads')",
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             VALUES($1,'upload-queue',1,'Queued','queued',1)",
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
             VALUES($1,'upload-ticket','UPLOAD-1',1,'upload-epic','upload-queue','Upload clip','work','ready')",
        ] {
            sqlx::query(statement).bind(PROJECT).execute(&mut *db).await.unwrap();
        }
        db.commit().await.unwrap();
    }

    pub(super) async fn edit_ticket(&self, trashed: bool) {
        let result = sqlx::query(
            "UPDATE checklist.tickets SET title='Retitled clip',revision=revision+1,trashed=$2
             WHERE project_id=$1 AND id='upload-ticket'",
        )
        .bind(PROJECT)
        .bind(trashed)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        assert_eq!(result.rows_affected(), 1);
    }

    pub(super) async fn expire_original_deadline(&self, reservation: &Reservation) {
        const PAST: &str = "2000-01-01T00:00:00Z";
        let mut db = self.fixture.pool.begin().await.unwrap();
        let expired = sqlx::query(
            "UPDATE checklist.uploads SET expires_at=$2::text::timestamptz WHERE id=$1 AND state='reserved'",
        )
        .bind(reservation.upload()).bind(PAST).execute(&mut *db).await.unwrap();
        assert_eq!(expired.rows_affected(), 1);
        let receipt = sqlx::query(
            "UPDATE checklist.commands SET result=jsonb_set(result,'{expires_at}',to_jsonb($2::text))
             WHERE command_id=$1 AND method='upload_reserve' AND state='succeeded'",
        )
        .bind(reservation.selector["reservation_command_id"].as_str().unwrap())
        .bind(PAST)
        .execute(&mut *db).await.unwrap();
        assert_eq!(receipt.rows_affected(), 1);
        db.commit().await.unwrap();
    }

    pub(super) async fn agent(&self) -> Credentials {
        let key = Key::new();
        let mut approval = machine_approval(Permission::Write);
        let mut binding = native_binding();
        binding.capabilities = ["attachment_add".to_owned()].into();
        approval.workspaces[0].capabilities = binding.capabilities.clone();
        let machine = self
            .fixture
            .enroll_approved_machine("upload-fixture-machine", &key, approval)
            .await;
        self.fixture.agent(&key, &machine, &binding).await
    }

    pub(super) async fn grants(&self, upload: Uuid) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.transfer_grants WHERE upload_id=$1")
            .bind(upload)
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }

    pub(super) async fn reservations(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.uploads")
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }

    pub(super) async fn journal_has_handle(&self, original: &Reservation) -> bool {
        sqlx::query_scalar("SELECT result ? 'transfer' FROM checklist.commands WHERE command_id=$1")
            .bind(
                original.selector["reservation_command_id"]
                    .as_str()
                    .unwrap(),
            )
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }

    pub(super) async fn note_admitted_put(&self, upload: Uuid) {
        let rows = sqlx::query("INSERT INTO checklist.transfer_admissions(id,grant_id,started_at,deadline)
            SELECT $1,id,now(),now()+interval '30 seconds' FROM checklist.transfer_grants WHERE upload_id=$2")
            .bind(Uuid::new_v4()).bind(upload).execute(&self.fixture.pool).await.unwrap();
        assert_eq!(rows.rows_affected(), 1);
    }

    pub(super) async fn note_ended_put(&self, upload: Uuid) {
        let result = sqlx::query(
            "UPDATE checklist.transfer_admissions a
             SET edge_ended_at=now(),proxy_ended_at=now(),finished_at=now()
             FROM checklist.transfer_grants g WHERE g.id=a.grant_id AND g.upload_id=$1",
        )
        .bind(upload)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        assert_eq!(result.rows_affected(), 1);
    }

    pub(super) async fn change_original_digest(&self, upload: Uuid) {
        sqlx::query(
            "UPDATE checklist.objects o SET sha256=$2 FROM checklist.uploads u
             WHERE u.id=$1 AND u.object_id=o.id",
        )
        .bind(upload)
        .bind(Digest::hash(b"other file").as_bytes())
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }

    pub(super) async fn fence_original_grant(&self) {
        sqlx::query("UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
            .bind(PROJECT).bind(OWNER_ID).execute(&self.fixture.pool).await.unwrap();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

pub(super) fn assembled_router(fixture: &Fixture, endpoint: &str) -> axum::Router {
    let (objects, transfer_origin) = object_services(fixture, endpoint);
    let config = Config {
        pool: fixture.pool.clone(),
        store: fixture.store.clone(),
        identity: fixture.service.clone(),
        verifier: *RECOVERY_TEST_KEY,
        cursor_key: [81; 32],
        key_version: 1,
        origin: Origin::parse("https://identity.example").unwrap(),
        transfer_origin: Some(transfer_origin.into()),
        objects: Some(objects),
    };
    let raw = |_: &axum::http::Extensions, body: String| body.into_response();
    Registry::new(config, watch::channel(()).1, |_, v| Json(v).into_response(), raw, |_, _| None)
        .routers()
        .ordinary
}

fn object_services(fixture: &Fixture, endpoint: &str) -> (ObjectServices, &'static str) {
    let transfer = "https://upload-edge.example";
    let region = "us-east-1";
    let auth = "fixture";
    let names = BucketNames::new("managed-fixture", "export-fixture").unwrap();
    let maintenance = Arc::new(
        Maintenance::new(
            MaintenanceEndpoint {
                url: endpoint,
                region,
                key: auth,
                secret: auth,
                ca: None,
            },
            names.clone(),
            fixture.pool.clone(),
        )
        .unwrap(),
    );
    let signer = Signer::new(transfer, region, auth, auth, names.clone()).unwrap();
    let bucket =
        checklist_object_operations::s3::connect(endpoint, region, names.managed(), auth, auth)
            .unwrap();
    let media = Arc::new(MediaObjects::new(
        maintenance.clone(),
        bucket,
        names.clone(),
        None,
    ));
    let objects = Arc::new(Objects::new(names, (*maintenance).clone(), Some(signer)));
    (
        ObjectServices {
            objects,
            media,
            maintenance,
        },
        transfer,
    )
}

pub(super) async fn send(request: reqwest::RequestBuilder, args: &Value) -> (StatusCode, Value) {
    let reply = request.body(args.to_string()).send().await.unwrap();
    assert_eq!(reply.headers()["cache-control"], "no-store");
    let status = reply.status();
    (
        status,
        serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap(),
    )
}

pub(super) fn succeed((status, body): (StatusCode, Value)) -> Value {
    assert_eq!(status, StatusCode::OK, "{}", body["error"]["code"]);
    body
}

pub(super) fn refused((status, body): (StatusCode, Value), expected: StatusCode) {
    assert_eq!(status, expected, "{}", body["error"]["code"]);
    assert!(body["data"]["transfer"].is_null());
}
