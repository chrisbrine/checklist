//! Shared event constructors, input validators, connection insert, and transaction result helpers.

use checklist_domain::identity::identifier_valid;
use checklist_integration_core::{
    IntegrationReasonCode, IntegrationRefusalCode, contains_raw_credential,
};
use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_events::EventDraft;
use checklist_store_integrations::{
    ConnectionRecord, CreateConnectionInput, CredentialStorage, IntegrationStoreError as Ise,
    connections::get_connection,
};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::{ApiError, bad};
use crate::types::connection_json;

type StorageParts<'a> = (Option<&'a [u8]>, Option<i16>, Option<&'a str>);

const INSERT_SQL: &str = "INSERT INTO checklist.integration_connections \
(created_by, expires_at, reason_code, state, permission_summary, missing_permissions, \
granted_scopes, vault_secret_name, credential_key_version, credential_ciphertext, \
credential_kind, setup_method, account_display, host, provider_id, id, \
last_checked_at, revision, created_at, updated_at, revoked_at) \
VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,\
clock_timestamp(),1,clock_timestamp(),clock_timestamp(),NULL)";

pub(crate) fn mk_event(
    (project_id, entity_id): (Option<&str>, Option<&str>),
    (actor, owner_proof_id): (&str, Option<Uuid>),
    kind: &str,
    entity_revision: Option<i64>,
    payload: Value,
) -> EventDraft {
    let vis = if project_id.is_some() {
        "project"
    } else {
        "owner"
    };
    EventDraft {
        id: Uuid::new_v4(),
        project_id: project_id.map(str::to_owned),
        entity_id: entity_id.map(str::to_owned),
        actor: actor.to_owned(),
        kind: kind.to_owned(),
        entity_kind: Some("integration".to_owned()),
        entity_revision,
        visibility: vis.to_owned(),
        visibility_key: None,
        owner_proof_id,
        payload,
    }
}

pub(crate) fn connection_event_reply(
    conn: ConnectionRecord,
    kind: &str,
    actor: &str,
    proof: Option<Uuid>,
) -> (Value, Vec<EventDraft>) {
    let p = json!({ "connection_id": conn.id, "provider_id": conn.provider_id, "state": conn.state, "revision": conn.revision });
    let ev = mk_event(
        (None, Some(&conn.id)),
        (actor, proof),
        kind,
        Some(conn.revision),
        p,
    );
    (
        json!({ "connection": connection_json(conn, true, 0) }),
        vec![ev],
    )
}

pub(crate) fn validate_scope_and_cap(conn_id: &str, scope: &str, cap: i32) -> Result<(), ApiError> {
    if !identifier_valid(conn_id) {
        return Err(bad("connection_id", "invalid connection_id"));
    }
    let s = scope.trim();
    if s.is_empty() || s.len() > 512 {
        return Err(bad("external_scope", "1..=512 bytes"));
    }
    if !(1..=100).contains(&cap) {
        return Err(bad("per_run_cap", "1..=100"));
    }
    Ok(())
}

pub(crate) fn work_from_result(
    res: Result<(Value, Vec<EventDraft>), ApiError>,
) -> TransactionWork<CommandOutcome> {
    match res {
        Ok((data, events)) => {
            let mut w = TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
                ReceiptBody::Inline(data),
            )));
            w.events = events;
            w
        }
        Err(err) => TransactionWork::new(CommandOutcome::Complete(Terminal::Failure {
            code: err.code,
            body: Some(ReceiptBody::Inline(err.details)),
        })),
    }
}

pub(crate) async fn create_connection_with_id(
    db: &mut PgConnection,
    connection_id: &str,
    input: &CreateConnectionInput,
) -> Result<ConnectionRecord, Ise> {
    if connection_id.trim().is_empty() {
        return Err(Ise::invalid("connection_id is empty"));
    }
    let (ct, key_ver, vault) = resolve_storage(&input.credential)?;
    let granted =
        serde_json::to_value(&input.granted_scopes).map_err(|_| Ise::invalid("scopes"))?;
    let missing =
        serde_json::to_value(&input.missing_permissions).map_err(|_| Ise::invalid("missing"))?;
    sqlx::query(INSERT_SQL)
        .bind(&input.created_by)
        .bind(input.expires_at)
        .bind(input.reason_code.map(IntegrationReasonCode::as_str))
        .bind(wire_enum(&input.initial_state)?)
        .bind(&input.permission_summary)
        .bind(missing)
        .bind(granted)
        .bind(vault)
        .bind(key_ver)
        .bind(ct)
        .bind(wire_enum(&input.credential_kind)?)
        .bind(wire_enum(&input.setup_method)?)
        .bind(input.account_display.trim())
        .bind(input.host.trim().to_ascii_lowercase())
        .bind(&input.provider_id)
        .bind(connection_id)
        .execute(&mut *db)
        .await?;
    get_connection(db, connection_id).await
}

fn resolve_storage(cred: &CredentialStorage) -> Result<StorageParts<'_>, Ise> {
    match cred {
        CredentialStorage::Ciphertext {
            ciphertext,
            key_version,
        } if !ciphertext.is_empty() && *key_version > 0 => {
            Ok((Some(ciphertext.as_slice()), Some(*key_version), None))
        }
        CredentialStorage::Ciphertext { .. } => Err(Ise::invalid("invalid ciphertext")),
        CredentialStorage::VaultSecret { vault_secret_name } => {
            if contains_raw_credential(vault_secret_name) {
                return Err(Ise::refusal(
                    IntegrationRefusalCode::IntegrationCredentialInMcpArg,
                    "raw credential",
                ));
            }
            let t = vault_secret_name.trim();
            if t.is_empty() || t.len() > 255 {
                return Err(Ise::invalid("invalid vault name"));
            }
            Ok((None, None, Some(t)))
        }
    }
}

fn wire_enum<T: Serialize>(v: &T) -> Result<String, Ise> {
    serde_json::to_value(v)
        .ok()
        .and_then(|x| x.as_str().map(str::to_owned))
        .ok_or_else(|| Ise::invalid("enum"))
}
