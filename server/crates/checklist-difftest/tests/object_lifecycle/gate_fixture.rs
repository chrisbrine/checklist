use super::*;
use checklist_object_operations::backend::MaintenanceEndpoint;
use checklist_store_core::{Identity, InitialMode, initialize};

pub(super) struct Fixture {
    database: String,
    pub(super) garage: SocketAddr,
    pub(super) pool: PgPool,
    pub(super) service: Arc<Objects>,
    pub(super) server: Uuid,
    pub(super) incarnation: Uuid,
    pub(super) project: String,
    pub(super) ticket: String,
}

impl Fixture {
    pub(super) async fn new() -> Self {
        let base = std::env::var("CHECKLIST_TEST_DATABASE_URL").expect("disposable PostgreSQL URL");
        let mut database = Url::parse(&base).expect("fixture URL");
        assert_eq!(database.host_str(), Some("127.0.0.1"));
        assert!(database.password().is_none());
        let garage: SocketAddr = std::env::var("CHECKLIST_TEST_S3_ADDR")
            .expect("disposable Garage address")
            .parse()
            .unwrap();
        assert!(garage.ip().is_loopback());

        let pool = create_fixture_database(&base, &mut database).await;
        let (server, incarnation) = initialize_fixture_schema(&pool).await;
        let project = Uuid::new_v4().to_string();
        let ticket = Uuid::new_v4().to_string();
        seed_fixture_project(&pool, &project, &ticket).await;
        let names = buckets();
        let maintenance = Maintenance::new(
            MaintenanceEndpoint {
                url: &format!("http://{garage}"),
                region: "us-east-1",
                key: fixture_constant("KEY"),
                secret: fixture_constant("SECRET"),
                ca: None,
            },
            names.clone(),
            pool.clone(),
        )
        .unwrap();
        let signer = Signer::new(
            ORIGIN,
            "us-east-1",
            fixture_constant("KEY"),
            fixture_constant("SECRET"),
            names,
        )
        .unwrap();
        Self {
            database: database.into(),
            garage,
            pool,
            service: Arc::new(Objects::new(buckets(), maintenance, Some(signer))),
            server,
            incarnation,
            project,
            ticket,
        }
    }

    pub(super) async fn owner(&self) -> String {
        let owner = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
            VALUES($1,$1,'owner_device',1,clock_timestamp())",
        )
        .bind(&owner)
        .execute(&self.pool)
        .await
        .unwrap();
        self.grant_owner(&owner).await;
        owner
    }

    pub(super) async fn grant_owner(&self, owner: &str) {
        sqlx::query(
            "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
            VALUES($1,$2,1,'[]')",
        )
        .bind(&self.project)
        .bind(owner)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    pub(super) async fn brokered_reader(&self) -> (String, String) {
        let machine = Uuid::new_v4().to_string();
        let workspace = Uuid::new_v4().to_string();
        let reader = Uuid::new_v4().to_string();
        let mut db = self.tx().await;
        sqlx::query(
            "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
            VALUES ($1,$1,'machine',1,now()),($2,$2,'agent_session',1,now())",
        )
        .bind(&machine)
        .bind(&reader)
        .execute(&mut *db)
        .await
        .unwrap();
        sqlx::query(r#"INSERT INTO checklist.identity_machines VALUES($1,'["codex"]')"#)
            .bind(&machine)
            .execute(&mut *db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.workspace_grants(id,project_id,machine_id,revision,root_ref,
                 root_fingerprint,binding_scope,permission) VALUES($1,$2,$3,1,'fixture',$4,'fixture','read')")
            .bind(&workspace).bind(&self.project).bind(&machine).bind([42u8;32].as_slice())
            .execute(&mut *db).await.unwrap();
        sqlx::query(r#"INSERT INTO checklist.identity_workspace_capabilities VALUES($1,'["attachment_read"]')"#)
            .bind(&workspace).execute(&mut *db).await.unwrap();
        sqlx::query(r#"INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
            VALUES($1,$2,1,NULL,'["attachment_read"]'),($1,$3,1,$4,'["attachment_read"]')"#)
            .bind(&self.project).bind(&machine).bind(&reader).bind(&workspace)
            .execute(&mut *db).await.unwrap();
        sqlx::query("INSERT INTO checklist.sessions(id,revision,principal,machine_id,provider,authorization_generation,state)
            VALUES($1,1,$1,$2,'codex',1,'active')")
            .bind(&reader).bind(&machine).execute(&mut *db).await.unwrap();
        let attestation = serde_json::json!({
            "workspace_id": workspace, "root_ref": "fixture", "root_fingerprint": "2a".repeat(32),
            "binding_scope": "fixture", "provider": "codex", "roles": ["worker"],
            "capabilities": ["attachment_read"]
        });
        sqlx::query("INSERT INTO checklist.identity_broker_sessions VALUES($1,1,$2,1,1,$3)")
            .bind(&reader)
            .bind(&workspace)
            .bind(attestation)
            .execute(&mut *db)
            .await
            .unwrap();
        db.commit().await.unwrap();
        (reader, workspace)
    }

    pub(super) async fn tx(&self) -> Transaction<'static, Postgres> {
        self.pool.begin().await.unwrap()
    }

    pub(super) async fn reserve(&self, owner: &str, bytes: &[u8], old: Option<&Upload>) -> Upload {
        let mut db = self.tx().await;
        let upload = self
            .service
            .reserve(
                &mut db,
                &self.project,
                &issuer(owner),
                &Reserve {
                    task_id: Some(self.ticket.clone()),
                    kind: Kind::Attachment,
                    object_series_id: old.map(|upload| upload.object_series_id),
                    expected_object_id: old.map(|upload| upload.object_id),
                    name: "naïve + file.txt".into(),
                    size: bytes.len() as u64,
                    sha256: Digest::hash(bytes).to_string(),
                },
            )
            .await
            .unwrap();
        db.commit().await.unwrap();
        upload
    }

    pub(super) async fn put_handle(&self, owner: &str, upload: &Upload) -> Option<SignedTransfer> {
        let mut db = self.tx().await;
        let handle = self
            .service
            .upload_handle(&mut db, &self.project, &issuer(owner), upload.upload_id)
            .await
            .unwrap();
        db.commit().await.unwrap();
        handle.map(|(handle, _)| handle)
    }

    pub(super) async fn wait_finished(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let active: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.transfer_admissions WHERE finished_at IS NULL
                 AND deadline>clock_timestamp())",
            )
            .fetch_one(&self.pool)
            .await
            .unwrap();
            if !active {
                break;
            }
            assert!(Instant::now() < deadline, "both transfer hops did not end");
            sleep(Duration::from_millis(10)).await;
        }
    }

    pub(super) async fn lease(
        &self,
        owner: &str,
        upload: &Upload,
        offset: u64,
        length: u64,
    ) -> Lease {
        let mut db = self.tx().await;
        let lease = self
            .service
            .lease(
                &mut db,
                &self.project,
                &issuer(owner),
                &Read {
                    attachment_id: upload.object_series_id.to_string(),
                    representation: Representation::Original,
                    object_version: None,
                    offset: Some(offset),
                    length: Some(length),
                },
            )
            .await
            .unwrap();
        db.commit().await.unwrap();
        lease
    }

    pub(super) async fn get_handle(&self, owner: &str, lease: &Lease) -> Option<SignedTransfer> {
        let mut db = self.tx().await;
        let grant = self
            .service
            .read_handle(&mut db, &self.project, &issuer(owner), lease)
            .await
            .unwrap();
        db.commit().await.unwrap();
        grant.map(|(handle, _)| handle)
    }

    pub(super) async fn release(&self, owner: &str, lease: &Lease) -> &'static str {
        let mut db = self.tx().await;
        let state = self
            .service
            .release_reader(&mut db, &self.project, &issuer(owner), &lease.read_hold_id)
            .await
            .unwrap();
        db.commit().await.unwrap();
        state
    }

    pub(super) async fn gateway(&self, upstream: SocketAddr, deadline: Duration) -> Gateway {
        let cert = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
        let der = cert.cert.der().clone();
        let tls =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![der.clone()],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                        cert.signing_key.serialize_der(),
                    )),
                )
                .unwrap();
        let mut authority =
            EdgeAuthority::connect(&self.database, self.server, self.incarnation, None)
                .await
                .unwrap();
        authority.shorten_deadline(deadline).unwrap();
        let edge = Arc::new(Edge::new(authority, upstream, ORIGIN, buckets(), tls).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let runner = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                edge.accept(socket);
            }
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .add_root_certificate(reqwest::Certificate::from_der(&der).unwrap())
            .resolve(HOST, address)
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Gateway {
            client,
            port: address.port(),
            runner,
        }
    }
}

pub(super) fn issuer(id: &str) -> Issuer<'_> {
    Issuer {
        id,
        owner: true,
        capability: "attachment_add",
        write: true,
    }
}

fn buckets() -> BucketNames {
    BucketNames::new(fixture_constant("MANAGED"), fixture_constant("EXPORTS")).unwrap()
}

pub(super) struct Gateway {
    client: reqwest::Client,
    port: u16,
    runner: JoinHandle<()>,
}
impl Drop for Gateway {
    fn drop(&mut self) {
        self.runner.abort();
    }
}
impl Gateway {
    pub(super) async fn send(
        &self,
        method: Method,
        grant: &SignedTransfer,
        body: &[u8],
    ) -> reqwest::Response {
        let mut url = grant.url.clone();
        url.set_port(Some(self.port)).unwrap();
        let request = self
            .client
            .request(method.clone(), url)
            .header("host", HOST)
            .headers(grant.headers.clone());
        let request = if method == Method::PUT {
            request.body(body.to_owned())
        } else {
            request
        };
        request
            .send()
            .await
            .unwrap_or_else(|_| panic!("exact transfer request failed"))
    }
}

async fn create_fixture_database(base: &str, database: &mut Url) -> PgPool {
    let make_pool = |url: &str| {
        PgPoolOptions::new().max_connections(8).connect_lazy_with(
            PgConnectOptions::from_str(url)
                .unwrap()
                .disable_statement_logging(),
        )
    };
    let root = make_pool(base);
    let name = format!("fixture_4a_{}", Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&root)
        .await
        .unwrap();
    root.close().await;
    database.set_path(&name);

    make_pool(database.as_str())
}

async fn initialize_fixture_schema(pool: &PgPool) -> (Uuid, Uuid) {
    let postgres: String = sqlx::query_scalar("SHOW server_version_num")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(postgres.starts_with("19"), "fixture requires PostgreSQL 19");
    for migration in [
        BASELINE,
        BASELINE_RESERVATIONS,
        BASELINE_TRANSFERS,
        IDENTITY,
        LIFECYCLE,
    ] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql(migration).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    let server = Uuid::new_v4();
    let incarnation = Uuid::new_v4();
    initialize(
        pool,
        Identity {
            server_id: server,
            incarnation,
        },
        InitialMode::Writable,
    )
    .await
    .expect("initialize fixture installation and removal fence");
    (server, incarnation)
}

async fn seed_fixture_project(pool: &PgPool, project: &str, ticket: &str) {
    sqlx::query("INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,policy_revision,
            taxonomy_revision,settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
            VALUES($1,1,'Fixture','FX','owner_only',1,1,1,1,30,2,2,1)")
            .bind(project).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)")
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
            VALUES($1,'fixture-ready',1,'Ready','queued',1)",
    )
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
            VALUES($1,'fixture-epic','FX-E1',1,'Fixture')",
    )
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,created_at,updated_at)
            VALUES($1,$2,'FX-1',1,'fixture-epic','fixture-ready','Fixture','ready',clock_timestamp(),clock_timestamp())")
            .bind(project).bind(ticket).execute(pool).await.unwrap();
}
