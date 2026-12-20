//! A real object service on the gate's PostgreSQL 19 and Garage, with uploads left in the
//! states that an interrupted commit drive leaves behind.

use crate::identity_fixture::{Fixture, OWNER_ID, PROJECT};
use checklist_domain::identity::Digest;
use checklist_object_operations::{
    backend::{BucketNames, Locator, Maintenance, MaintenanceEndpoint, Signer},
    backups::ExactStorage,
    uploads::{Reserve, Upload},
    versions::{Issuer, Kind, Objects},
};
use checklist_store_core::Primary;
use checklist_store_native::upload_reconcile;
use checklist_store_runtime::base::fixture;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

const ORIGIN: &str = "https://upload-reconcile.example";

pub(crate) struct Env {
    pub(crate) fixture: Fixture,
    pub(crate) objects: Objects,
    storage: ExactStorage,
}

/// The original issuer: the fixture owner's device, as a writer of attachments.
pub(crate) fn issuer() -> Issuer<'static> {
    Issuer {
        id: OWNER_ID,
        owner: true,
        capability: "attachment_add",
        write: true,
    }
}

impl Env {
    pub(crate) async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let database = fixture
            .pool
            .connect_options()
            .get_database()
            .map(str::to_owned);
        eprintln!(
            "upload_reconcile fixture database: {}",
            database.unwrap_or_default()
        );
        let garage = std::env::var("CHECKLIST_TEST_S3_ADDR").expect("disposable Garage");
        let url = format!("http://{garage}");
        let names = BucketNames::new(constant("MANAGED"), constant("EXPORTS")).unwrap();
        let (key, secret) = (constant("KEY"), constant("SECRET"));
        let endpoint = MaintenanceEndpoint {
            url: &url,
            region: "us-east-1",
            key,
            secret,
            ca: None,
        };
        let maintenance = Maintenance::new(endpoint, names.clone(), fixture.pool.clone()).unwrap();
        let signer = Signer::new(ORIGIN, "us-east-1", key, secret, names.clone()).unwrap();
        let storage =
            ExactStorage::connect(&url, "us-east-1", key, secret, None, constant("MANAGED"))
                .unwrap();
        let objects = Objects::new(names, maintenance, Some(signer));
        sqlx::query(include_str!("seed_board.sql"))
            .bind(PROJECT)
            .execute(&fixture.pool)
            .await
            .unwrap();
        Self {
            fixture,
            objects,
            storage,
        }
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.fixture.pool
    }

    pub(crate) async fn ticket(&self) -> String {
        let ticket = Uuid::new_v4().to_string();
        let sql = "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,
                title,readiness,created_at,updated_at) VALUES($1,$2,'UR-'||substr($2,1,8),1,
                'reconcile-epic','reconcile-ready','Upload target','ready',now(),now())";
        sqlx::query(sql)
            .bind(PROJECT)
            .bind(&ticket)
            .execute(self.pool())
            .await
            .unwrap();
        ticket
    }

    /// Reserve, stage the exact bytes and finish their PUT admission, as the edge would.
    pub(crate) async fn staged(&self, ticket: &str, kind: Kind, bytes: &[u8]) -> Upload {
        let name = if kind == Kind::SourceCapture {
            "source.checklist"
        } else {
            "ledger.sha256"
        };
        let args = Reserve {
            task_id: Some(ticket.into()),
            kind,
            object_series_id: None,
            expected_object_id: None,
            name: name.into(),
            size: bytes.len() as u64,
            sha256: Digest::hash(bytes).to_string(),
        };
        let (owner, mut db) = (issuer(), self.pool().begin().await.unwrap());
        let upload = self
            .objects
            .reserve(&mut db, PROJECT, &owner, &args)
            .await
            .unwrap();
        let handle = self
            .objects
            .upload_handle(&mut db, PROJECT, &owner, upload.upload_id);
        let (grant, _) = handle.await.unwrap().expect("signed staging PUT");
        db.commit().await.unwrap();
        self.storage
            .upload_bytes(&grant.binding.locator, bytes)
            .await
            .unwrap();
        let sql = "INSERT INTO checklist.transfer_admissions
                (id,grant_id,started_at,deadline,finished_at,edge_ended_at,proxy_ended_at)
            SELECT $1,id,now(),now()+interval '1 minute',now(),now(),now()
            FROM checklist.transfer_grants WHERE upload_id=$2";
        let finished = sqlx::query(sql).bind(Uuid::new_v4()).bind(upload.upload_id);
        finished.execute(self.pool()).await.unwrap();
        upload
    }

    /// Claim the commit: the upload is `copying` and its PUT admission closed.
    pub(crate) async fn claim(&self, upload: &Upload) -> Uuid {
        let (owner, command) = (issuer(), Uuid::new_v4());
        let mut db = self.pool().begin().await.unwrap();
        let claimed =
            self.objects
                .claim_commit(&mut db, PROJECT, &owner, upload.upload_id, command);
        claimed.await.unwrap();
        db.commit().await.unwrap();
        command
    }

    /// Dispatch and copy through the request path, then stop before `finish_commit`:
    /// the upload is `copy_dispatched` and its exact bytes are at the destination.
    pub(crate) async fn dispatched(&self, upload: &Upload) -> Uuid {
        let (owner, command) = (issuer(), self.claim(upload).await);
        let mut db = self.pool().begin().await.unwrap();
        let prepared =
            self.objects
                .prepare_commit(&mut db, PROJECT, &owner, upload.upload_id, command);
        let plan = prepared.await.unwrap();
        db.commit().await.unwrap();
        assert!(self.objects.copy(&plan).await.unwrap().verified());
        command
    }

    /// The drive died right after its one-shot dispatch committed: no bytes were copied.
    pub(crate) async fn dispatched_without_copy(&self, upload: &Upload) -> Uuid {
        let command = self.claim(upload).await;
        let sql =
            "UPDATE checklist.uploads SET state='copy_dispatched',revision=revision+1 WHERE id=$1";
        sqlx::query(sql)
            .bind(upload.upload_id)
            .execute(self.pool())
            .await
            .unwrap();
        command
    }

    /// Record the commit operation exactly as the reclaim turn leaves it: failed,
    /// interrupted, recoverable and outcome-unknown, `age` ago.
    pub(crate) async fn interrupted(&self, upload: &Upload, method: &str, age: &str) -> Uuid {
        self.operation(upload, (method, age), true).await
    }

    /// A drive that started `age` ago and stamped its unleased job only then.
    pub(crate) async fn running(&self, upload: &Upload, age: &str) -> Uuid {
        let operation = self.operation(upload, ("upload_commit", age), false).await;
        let job = sqlx::query(include_str!("drive_job.sql"))
            .bind(operation)
            .bind(PROJECT)
            .bind(age);
        job.execute(self.pool()).await.unwrap();
        operation
    }

    async fn operation(
        &self,
        upload: &Upload,
        (method, age): (&str, &str),
        interrupted: bool,
    ) -> Uuid {
        let operation = Uuid::new_v4();
        let seed = sqlx::query(include_str!("operation.sql"))
            .bind(upload.upload_id)
            .bind(PROJECT)
            .bind(method)
            .bind(age)
            .bind(operation)
            .bind(interrupted);
        seed.execute(self.pool()).await.unwrap();
        operation
    }

    /// The service's verified primary, shared with the fixture's store.
    pub(crate) fn primary(&self) -> &Primary {
        fixture::primary(&self.fixture.store)
    }

    pub(crate) async fn reconcile(&self) -> usize {
        let (settled, codes) = self.turn(self.primary()).await;
        assert!(codes.is_empty(), "reconcile refused: {codes:?}");
        settled
    }

    /// One turn on `primary`: (settled uploads, refusal codes).
    pub(crate) async fn turn(&self, primary: &Primary) -> (usize, Vec<String>) {
        let maintenance = self.objects.maintenance();
        let (settled, refused) = upload_reconcile::turn(maintenance, primary).await;
        let codes = refused.iter().map(|error| error.code().to_owned());
        (settled, codes.collect())
    }

    /// (upload state, object state).
    pub(crate) async fn states(&self, upload: &Upload) -> (String, String) {
        let sql = "SELECT u.state,o.state FROM checklist.uploads u
                   JOIN checklist.objects o ON o.id=u.object_id WHERE u.id=$1";
        sqlx::query_as(sql)
            .bind(upload.upload_id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    pub(crate) async fn description(&self, upload: &Upload) -> Option<String> {
        let sql = "SELECT details->>'description' FROM checklist.attachments WHERE project_id=$1 AND id=$2";
        let series = upload.object_series_id.to_string();
        let query = sqlx::query_scalar(sql).bind(PROJECT).bind(series);
        query.fetch_one(self.pool()).await.unwrap()
    }

    pub(crate) async fn cleanup_receipt(&self, upload: &Upload) -> Option<Value> {
        let sql = "SELECT details FROM checklist.internal_receipts WHERE id=$1 AND family='upload_cleanup'";
        let id = format!("upload-cleanup:{}", upload.upload_id);
        sqlx::query_scalar(sql)
            .bind(id)
            .fetch_optional(self.pool())
            .await
            .unwrap()
    }

    async fn destination(&self, upload: &Upload) -> Locator {
        let sql = "SELECT bucket,object_key FROM checklist.objects WHERE id=$1";
        let (bucket, key): (String, String) = sqlx::query_as(sql)
            .bind(upload.object_id)
            .fetch_one(self.pool())
            .await
            .unwrap();
        Locator::new(&bucket, &key).unwrap()
    }

    pub(crate) async fn destination_present(&self, upload: &Upload) -> bool {
        let locator = self.destination(upload).await;
        let present = self.objects.maintenance().present(&locator, false);
        present.await.unwrap()
    }

    pub(crate) async fn write_destination(&self, upload: &Upload, bytes: &[u8]) {
        let locator = self.destination(upload).await;
        self.storage.upload_bytes(&locator, bytes).await.unwrap();
    }

    pub(crate) async fn execute(&self, sql: &str, id: Uuid) {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .execute(self.pool())
            .await
            .unwrap();
    }

    /// (revision, status, attachment rows) of one ticket, to prove settlement leaves it alone.
    pub(crate) async fn ticket_state(&self, ticket: &str) -> (i64, String, i64) {
        let sql = "SELECT t.revision::bigint,t.status_id::text,(SELECT count(*) FROM checklist.attachments a
                   WHERE a.project_id=t.project_id AND a.task_id=t.id) FROM checklist.tickets t
                   WHERE t.project_id=$1 AND t.id=$2";
        sqlx::query_as(sql)
            .bind(PROJECT)
            .bind(ticket)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }
}

fn constant(name: &str) -> &'static str {
    include_str!("../../../checklist-transfer-edge/src/transfer_edge/qualification/mod.rs")
        .lines()
        .find_map(|line| {
            let value = line.strip_prefix("const ")?.strip_prefix(name)?;
            value.strip_prefix(": &str = \"")?.strip_suffix("\";")
        })
        .expect("known synthetic Garage fixture constant")
}
