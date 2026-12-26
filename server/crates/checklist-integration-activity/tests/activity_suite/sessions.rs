//! DB-backed `TestSnapshotStore`, live agent session seeding and inbox helpers (`CL-750`).

use std::collections::BTreeMap;
use std::sync::Mutex;

use checklist_domain::identity::Audience;
use checklist_integration_activity::{
    ActivityError, SnapshotAttachmentStore, SnapshotFuture, SnapshotWriteRequest,
    StoredSnapshotAttachment, serialize_snapshot_bounded,
};
use checklist_integration_core::ExternalItem;
use checklist_store_communication_service::communication::inbox;
use checklist_store_identity::CredentialIdentity;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::fixture::PROJECT_ID;

pub(crate) struct TestSnapshotStore {
    pool: PgPool,
    blobs: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl TestSnapshotStore {
    pub(crate) fn new(pool: PgPool) -> Self {
        Self {
            pool,
            blobs: Mutex::new(BTreeMap::new()),
        }
    }

    pub(crate) fn blob(&self, attachment_id: &str) -> Option<Vec<u8>> {
        self.blobs.lock().unwrap().get(attachment_id).cloned()
    }

    pub(crate) async fn seed_item_snapshot(
        &self,
        project_id: &str,
        task_id: &str,
        item: &ExternalItem,
    ) -> String {
        let (bytes, sha256) = serialize_snapshot_bounded(item).unwrap();
        let stored = self
            .save_snapshot(SnapshotWriteRequest {
                project_id: project_id.to_owned(),
                task_id: task_id.to_owned(),
                provider_id: item.provider_id.clone(),
                external_item_id: item.external_id.clone(),
                external_key: item.external_key.clone(),
                filename: "external-snapshot.json".to_owned(),
                bytes,
                sha256,
                existing_attachment_id: None,
            })
            .await
            .unwrap();
        stored.attachment_id
    }
}

impl SnapshotAttachmentStore for TestSnapshotStore {
    fn load_snapshot<'a>(
        &'a self,
        _project_id: &'a str,
        _task_id: &'a str,
        attachment_id: &'a str,
    ) -> SnapshotFuture<'a, Result<Option<Vec<u8>>, ActivityError>> {
        let data = self.blob(attachment_id);
        Box::pin(async move { Ok(data) })
    }

    fn save_snapshot<'a>(
        &'a self,
        request: SnapshotWriteRequest,
    ) -> SnapshotFuture<'a, Result<StoredSnapshotAttachment, ActivityError>> {
        Box::pin(async move {
            let attachment_id = Uuid::new_v4().to_string();
            let byte_len = request.bytes.len();
            let meta = json!({
                "provider_id": request.provider_id,
                "content_type": "application/json",
            });
            insert_snapshot_attachment(&self.pool, &attachment_id, &request, &meta).await?;
            self.blobs
                .lock()
                .unwrap()
                .insert(attachment_id.clone(), request.bytes);
            Ok(StoredSnapshotAttachment {
                attachment_id,
                filename: request.filename,
                bytes: byte_len,
                sha256: request.sha256,
            })
        })
    }
}

async fn insert_snapshot_attachment(
    pool: &PgPool,
    attachment_id: &str,
    req: &SnapshotWriteRequest,
    meta: &Value,
) -> Result<(), ActivityError> {
    let sql = "INSERT INTO checklist.attachments
               (id, project_id, task_id, artifact_id, revision, name, mode,
                availability, size, sha256, details, created_at)
               VALUES ($1, $2, $3, $1, 1, $4, 'managed', 'available',
                       $5, $6, $7, clock_timestamp())";
    sqlx::query(sql)
        .bind(attachment_id)
        .bind(&req.project_id)
        .bind(&req.task_id)
        .bind(&req.filename)
        .bind(req.bytes.len() as i64)
        .bind(req.sha256.as_slice())
        .bind(meta)
        .execute(pool)
        .await?;
    Ok(())
}

pub(crate) async fn seed_live_session(pool: &PgPool, session_id: &str, provider: &str) {
    let machine_id = format!("mach-{session_id}");
    seed_session_identity(pool, session_id, &machine_id, provider).await;
    seed_session_grants(pool, session_id, &machine_id).await;
}

async fn seed_session_identity(pool: &PgPool, session_id: &str, machine_id: &str, provider: &str) {
    sqlx::query(
        "INSERT INTO checklist.issuer_bindings(id, principal, kind, generation, created_at)
         VALUES ($1, $1, 'agent_session', 1, clock_timestamp()),
                ($2, $2, 'machine', 1, clock_timestamp())",
    )
    .bind(session_id)
    .bind(machine_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.identity_machines(issuer_id, providers) VALUES ($1, '[\"codex\",\"claude\"]')",
    )
    .bind(machine_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.workspace_grants
             (id, project_id, machine_id, revision, root_ref, root_fingerprint, binding_scope, permission)
         VALUES ($1, $2, $1, 1, $1, decode(repeat('00', 32), 'hex'), 'codex_cli', 'write')",
    )
    .bind(machine_id)
    .bind(PROJECT_ID)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.sessions
             (id, revision, principal, machine_id, provider, native_installation,
              native_conversation_id, authorization_generation, state)
         VALUES ($1, 1, $1, $2, $3, 'inst', $1, 1, 'active')",
    )
    .bind(session_id)
    .bind(machine_id)
    .bind(provider)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_session_grants(pool: &PgPool, session_id: &str, machine_id: &str) {
    sqlx::query(
        "INSERT INTO checklist.identity_workspace_capabilities(workspace_id, capabilities)
         VALUES ($1, '[\"message_send\",\"session_inbox\"]')",
    )
    .bind(machine_id)
    .execute(pool)
    .await
    .unwrap();
    for issuer in [session_id, machine_id] {
        sqlx::query(
            "INSERT INTO checklist.project_grants(project_id, issuer_id, generation, workspace_id, capabilities)
             VALUES ($1, $2, 1, $3, '[\"message_send\",\"session_inbox\"]')",
        )
        .bind(PROJECT_ID)
        .bind(issuer)
        .bind(machine_id)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.identity_broker_sessions
             (session_id, machine_generation, workspace_id, workspace_revision,
              machine_grant_generation, attestation)
         VALUES ($1, 1, $2, 1, 1,
                 '{\"roles\":[\"worker\",\"orchestrator\"],\"capabilities\":[\"message_send\",\"session_inbox\"],\"binding_scope\":\"codex_cli\"}')",
    )
    .bind(session_id)
    .bind(machine_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.session_projects
             (project_id, session_id, workspace_id, generation, status, inbox_ordinal)
         VALUES ($1, $2, $3, 1, 'active', 0)",
    )
    .bind(PROJECT_ID)
    .bind(session_id)
    .bind(machine_id)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) async fn assign_handler(pool: &PgPool, task_id: &str, session_id: &str) -> String {
    let attempt_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.attempts
             (project_id, id, revision, task_id, phase, state, principal, session_id,
              authorization_generation, started_at, details)
         VALUES ($1, $2, 1, $3, 'implementation', 'active', $4, $4, 1, clock_timestamp(), '{}'::jsonb)",
    )
    .bind(PROJECT_ID)
    .bind(&attempt_id)
    .bind(task_id)
    .bind(session_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.tickets
         SET active_attempt_id = $3, status_id = $4
         WHERE project_id = $1 AND id = $2",
    )
    .bind(PROJECT_ID)
    .bind(task_id)
    .bind(&attempt_id)
    .bind(format!("{PROJECT_ID}-st-a"))
    .execute(pool)
    .await
    .unwrap();
    attempt_id
}

pub(crate) async fn orchestrate_triage(pool: &PgPool, triage_id: &str, session_id: &str) {
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations
             (project_id, id, revision, triage_id, session_id, authorization_generation,
              state, started_at, details)
         VALUES ($1, $2, 1, $3, $4, 1, 'active', clock_timestamp(), '{}'::jsonb)",
    )
    .bind(PROJECT_ID)
    .bind(Uuid::new_v4().to_string())
    .bind(triage_id)
    .bind(session_id)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) async fn set_ticket_status(pool: &PgPool, task_id: &str, suffix: &str) {
    sqlx::query("UPDATE checklist.tickets SET status_id = $3 WHERE project_id = $1 AND id = $2")
        .bind(PROJECT_ID)
        .bind(task_id)
        .bind(format!("{PROJECT_ID}-st-{suffix}"))
        .execute(pool)
        .await
        .unwrap();
}

pub(crate) async fn read_inbox(pool: &PgPool, session_id: &str) -> Vec<Value> {
    let caller = CredentialIdentity {
        audience: Audience::Agent,
        id: session_id.into(),
        principal: session_id.into(),
        generation: 1,
        epoch: 1,
    };
    let raw = inbox(
        &mut pool.acquire().await.unwrap(),
        &caller,
        Some(PROJECT_ID),
        &[PROJECT_ID.into()],
        false,
        Vec::new(),
    )
    .await
    .unwrap();
    serde_json::from_str::<Value>(raw.get()).unwrap()["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}
