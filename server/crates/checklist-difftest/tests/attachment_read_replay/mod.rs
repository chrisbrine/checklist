//! CL-614: attachment_read stores its lease receipt, then signs the download
//! in a second transaction. The transfer_grants insert takes the shared
//! reference fence in a statement trigger. A signing failure is never reported
//! as `succeeded`, and a replay of the same command ID signs the one stored
//! lease again. The MCP tool returns this same result and refusal.

pub(crate) use checklist_difftest_support::identity as identity_fixture;
#[path = "../object_support/offline.rs"]
mod offline_objects;
#[path = "range_digest.rs"]
mod range_digest;

use checklist_api_objects::object_routes::{AttachmentCommand, AttachmentCommandFailure, ObjectCommands};
use identity_fixture::{Fixture, PROJECT, Signed, sign_command};
use offline_objects::{objects_at, offline_objects};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const ATTACHMENT: &str = "cl614-attachment";

const SEED: &str = "
INSERT INTO checklist.epics(project_id,id,key,revision,name)
    VALUES ('project-identity','cl614-epic','CL-E614',1,'Fixture');
INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
    VALUES ('project-identity','cl614-queued',1,'Queued','queued',1);
INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
    VALUES ('project-identity','cl614-ticket','CL-614',1,'cl614-epic','cl614-queued','Fixture','work','ready');
INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size,created_at)
    VALUES ('project-identity','cl614-attachment',1,'cl614-ticket','signed.txt','managed','available',
        sha256('signed'),6,clock_timestamp());
INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
        object_key,display_name,size,sha256,state,created_at,updated_at)
    VALUES ('c1614000-0000-4000-8000-000000000001','c1614000-0000-4000-8000-000000000002',
        'project-identity','cl614-ticket','attachment',1,1,'managed',
        'projects/project-identity/tickets/cl614-ticket/attachments/cl614-attachment/v1/signed.txt',
        'signed.txt',6,sha256('signed'),'available',clock_timestamp(),clock_timestamp());
INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
    VALUES ('c1614000-0000-4000-8000-000000000001','attachment','cl614-attachment','original',
        'project-identity','cl614-ticket',true);";

// Fails only the signing step: no transfer grant is inserted before the lease
// receipt commits. It refuses as a reference-fence lock timeout does.
const REFUSE_GRANTS: &str = "
CREATE FUNCTION checklist.cl614_refuse_grant() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION USING ERRCODE = '55P03', MESSAGE = 'injected signing failure'; END $$;
CREATE TRIGGER cl614_refuse_grant BEFORE INSERT ON checklist.transfer_grants
    FOR EACH STATEMENT EXECUTE FUNCTION checklist.cl614_refuse_grant();";
const ALLOW_GRANTS: &str = "DROP TRIGGER cl614_refuse_grant ON checklist.transfer_grants";

// Keeps the lease transaction open for a second while it holds the shared
// reference fence, so a retention writer can queue for the fence behind it.
const SLOW_LEASE: &str = "
CREATE FUNCTION checklist.cl614_slow_lease() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM checklist.epic_reference_fence WHERE singleton FOR SHARE;
    PERFORM pg_sleep(1);
    RETURN NULL;
END $$;
CREATE TRIGGER cl614_slow_lease AFTER INSERT ON checklist.storage_holds
    FOR EACH ROW WHEN (NEW.kind = 'reader') EXECUTE FUNCTION checklist.cl614_slow_lease();";

// Runs inside the lease transaction, so its change commits with the lease.
const IN_LEASE: &str = "
CREATE TRIGGER cl614_in_lease AFTER INSERT ON checklist.storage_holds
    FOR EACH ROW WHEN (NEW.kind = 'reader') EXECUTE FUNCTION checklist.cl614_in_lease();";
// A permanent signing failure: the reader's grant is revoked with the lease.
const REVOKE_WITH_LEASE: &str = "
CREATE FUNCTION checklist.cl614_in_lease() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE checklist.project_grants SET revoked_at=clock_timestamp()
        WHERE project_id=NEW.project_id AND revoked_at IS NULL;
    RETURN NULL;
END $$;";
// No transfer to sign: the read hold is closed with the lease.
const CLOSE_WITH_LEASE: &str = "
CREATE FUNCTION checklist.cl614_in_lease() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE checklist.storage_holds SET state='released',revision=revision+1,
        details=jsonb_set(details,'{closed}','true') WHERE id=NEW.id;
    RETURN NULL;
END $$;";

struct Harness {
    fixture: Fixture,
    commands: ObjectCommands,
    args: Value,
}

impl Harness {
    async fn new() -> Self {
        Self::build(None, args()).await
    }

    /// With `backend`, maintenance reads (such as a range digest) go there.
    async fn build(backend: Option<&str>, args: Value) -> Self {
        let fixture = Fixture::new().await;
        execute(&fixture, SEED).await;
        let objects = match backend {
            Some(url) => objects_at(&fixture.pool, url),
            None => offline_objects(&fixture.pool),
        };
        let commands = ObjectCommands::new(
            fixture.service.clone(),
            fixture.pool.clone(),
            Arc::new(objects),
        );
        Self {
            fixture,
            commands,
            args,
        }
    }

    async fn sign(&self) -> Signed {
        sign_command(&self.fixture, "attachment_read", Some(PROJECT), &self.args).await
    }

    async fn read(&self, signed: &Signed) -> Result<Value, AttachmentCommandFailure> {
        let command = AttachmentCommand::read(self.args.clone())?;
        let owner = &self.fixture.owner.access_token;
        self.commands
            .attachment(owner, PROJECT, command, signed.mutation())
            .await
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .bind(PROJECT)
            .bind(ATTACHMENT)
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }

    async fn hold(&self) -> String {
        sqlx::query_scalar(
            "SELECT id::text FROM checklist.storage_holds
             WHERE project_id=$1 AND attachment_id=$2 AND kind='reader'",
        )
        .bind(PROJECT)
        .bind(ATTACHMENT)
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap()
    }

    async fn leases(&self) -> i64 {
        self.count(
            "SELECT count(*) FROM checklist.storage_holds
             WHERE project_id=$1 AND attachment_id=$2 AND kind='reader'",
        )
        .await
    }

    async fn grants(&self) -> i64 {
        self.count(
            "SELECT count(*) FROM checklist.transfer_grants g JOIN checklist.storage_holds h ON h.id=g.hold_id
             WHERE h.project_id=$1 AND h.attachment_id=$2 AND g.method='GET'",
        )
        .await
    }

    async fn assert_signed_download(&self, reply: &Value, command: &str) {
        assert_eq!(reply["command_outcome"], "succeeded", "{reply}");
        assert_eq!(reply["command_id"], command);
        assert!(reply.get("error").is_none());
        let lease = &reply["data"];
        let transfer = &lease["transfer"];
        assert!(
            transfer["url"]
                .as_str()
                .is_some_and(|url| url.contains("X-Amz-Signature=")),
            "{transfer}"
        );
        assert!(transfer["expires_at"].is_string());
        let fresh: bool = sqlx::query_scalar(
            "SELECT count(*)=1 FROM checklist.transfer_grants
             WHERE hold_id=$1 AND method='GET' AND expires_at>clock_timestamp()",
        )
        .bind(lease["read_hold_id"].as_str().unwrap())
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap();
        assert!(fresh, "the transfer is bound to the one stored lease");
        assert_eq!(self.leases().await, 1);
    }
}

fn args() -> Value {
    json!({"attachment_id":ATTACHMENT,"representation":"original"})
}

async fn execute(fixture: &Fixture, sql: &'static str) {
    sqlx::raw_sql(sql).execute(&fixture.pool).await.unwrap();
}

#[checklist_test_pg::pg_test]
async fn read_signing_failure_after_the_lease_commit_is_replayable_not_succeeded() {
    let harness = Harness::new().await;
    let signed = harness.sign().await;
    let command = signed.mutation().command_id.to_owned();
    execute(&harness.fixture, REFUSE_GRANTS).await;
    let refused = harness.read(&signed).await.unwrap_err();
    execute(&harness.fixture, ALLOW_GRANTS).await;

    assert_eq!(refused.code, "RECEIPT_UNAVAILABLE");
    assert_eq!(refused.command, Some((command.clone(), "unknown")));
    let hold = harness.hold().await;
    assert_eq!(refused.details["replayable"], true);
    assert_eq!(refused.details["receipt_stored"], true);
    assert_eq!(refused.details["cause"], "OBJECT_STORE_UNAVAILABLE");
    assert_eq!(refused.details["read_hold_id"], hold);
    assert_eq!(refused.details["reason"], "receipt_read_failed");
    assert_eq!(refused.details["retryable"], true);
    let step = refused.details["next_step"].as_str().unwrap();
    assert!(
        step.contains("attachment_list") && !step.contains("batch_get"),
        "{step}"
    );
    assert_eq!(refused.details.as_object().unwrap().len(), 7);
    assert_eq!((harness.leases().await, harness.grants().await), (1, 0));

    let replayed = harness.read(&signed).await.unwrap();
    harness.assert_signed_download(&replayed, &command).await;
    assert_eq!(harness.grants().await, 1);
}

#[checklist_test_pg::pg_test]
async fn permanent_signing_failure_is_a_terminal_refusal_naming_the_hold() {
    let harness = Harness::new().await;
    let signed = harness.sign().await;
    let command = signed.mutation().command_id.to_owned();
    execute(&harness.fixture, REVOKE_WITH_LEASE).await;
    execute(&harness.fixture, IN_LEASE).await;
    let refused = harness.read(&signed).await.unwrap_err();

    assert_eq!(refused.code, "FORBIDDEN");
    assert_eq!(refused.command, Some((command, "rejected")));
    assert_eq!(
        refused.details,
        json!({"replayable":false,"receipt_stored":true,"cause":"FORBIDDEN",
            "read_hold_id":harness.hold().await})
    );
    assert_eq!((harness.leases().await, harness.grants().await), (1, 0));
}

#[checklist_test_pg::pg_test]
async fn a_stored_lease_without_a_transfer_states_the_reason() {
    let harness = Harness::new().await;
    let signed = harness.sign().await;
    execute(&harness.fixture, CLOSE_WITH_LEASE).await;
    execute(&harness.fixture, IN_LEASE).await;
    let reply = harness.read(&signed).await.unwrap();

    assert_eq!(reply["command_outcome"], "succeeded");
    assert!(reply["data"].get("transfer").is_none(), "{reply}");
    assert_eq!(
        reply["data"]["transfer_unavailable"]["reason"],
        "read_hold_closed"
    );
    assert!(reply["data"]["transfer_unavailable"]["affected_selector"].is_object());
    assert!(reply["data"]["transfer_unavailable"]["next_step"].is_object());
    assert_eq!(harness.grants().await, 0);
}

#[checklist_test_pg::pg_test]
async fn read_signing_queues_behind_a_retention_writer_instead_of_failing() {
    let harness = Harness::new().await;
    let signed = harness.sign().await;
    let command = signed.mutation().command_id.to_owned();
    execute(&harness.fixture, SLOW_LEASE).await;
    let pool = harness.fixture.pool.clone();
    let writer = tokio::spawn(async move {
        wait_for_sleeping_lease(&pool).await;
        let mut retention = pool.begin().await.unwrap();
        // Queued behind the lease transaction, this writer gets the fence when
        // the lease commits and holds it past one 1.5 s signing lock wait.
        sqlx::query("SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE")
            .execute(&mut *retention)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        retention.commit().await.unwrap();
    });
    let reply = harness.read(&signed).await;
    writer.await.unwrap();

    let reply = reply.unwrap_or_else(|refused| panic!("{refused:?}"));
    harness.assert_signed_download(&reply, &command).await;
}

async fn wait_for_sleeping_lease(pool: &sqlx::PgPool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let sleeping: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE wait_event='PgSleep' AND datname=current_database()",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if sleeping > 0 {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the lease transaction never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
