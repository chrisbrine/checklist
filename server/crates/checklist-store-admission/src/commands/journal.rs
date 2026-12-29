use super::{CommandRow, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Terminal};
use crate::CommandId;
use checklist_store_core::Error;
use sqlx::PgConnection;

pub(crate) async fn command_row(
    db: &mut PgConnection,
    principal: &str,
    id: &str,
) -> Result<Option<CommandRow>, Error> {
    Ok(sqlx::query_as!(
        CommandRow,
        r#"SELECT principal::text AS "principal!", command_id::text AS "command_id!",
                  project_id::text AS "project_id?", method, digest::bytea AS "digest?",
                  legacy_digest, incarnation, state,
                  (state = 'expired' OR COALESCE(replay_until <= clock_timestamp()
                      AND protected_refcount = 0, false)) AS "expired!",
                  result::jsonb AS "result?", payload_id, outcome_code
           FROM checklist.commands
           WHERE principal = $1 AND command_id = $2 AND receipt_kind = 'command'
           FOR UPDATE"#,
        principal,
        id
    )
    .fetch_optional(db)
    .await?)
}

pub(super) async fn is_legacy(db: &mut PgConnection, id: CommandId) -> Result<bool, Error> {
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT FROM checklist.legacy_command_ids WHERE command_id = $1) AS "reserved!""#,
        id.as_uuid()
    )
    .fetch_one(db)
    .await?)
}

pub(super) async fn legacy_row(
    db: &mut PgConnection,
    principal: &str,
    canonical: &str,
    project: Option<&str>,
) -> Result<Option<CommandRow>, Error> {
    let mut rows = sqlx::query_as!(
        CommandRow,
        r#"SELECT c.principal::text AS "principal!", c.command_id::text AS "command_id!",
                  c.project_id::text AS "project_id?", c.method, c.digest::bytea AS "digest?",
                  c.legacy_digest, c.incarnation, c.state,
                  (c.state = 'expired' OR COALESCE(c.replay_until <= clock_timestamp()
                      AND c.protected_refcount = 0, false)) AS "expired!",
                  c.result::jsonb AS "result?", c.payload_id, c.outcome_code
           FROM checklist.legacy_principal_bindings b
           JOIN checklist.promotion_boundary p ON p.source_snapshot_id = b.source_snapshot_id
           JOIN checklist.commands c ON c.principal = b.legacy_principal
           WHERE b.verified_principal = $1 AND lower(c.command_id COLLATE "C") = $2
             AND c.project_id IS NOT DISTINCT FROM $3 AND c.receipt_kind = 'command'
             AND c.legacy_digest IS NOT NULL
           LIMIT 2 FOR UPDATE OF c"#,
        principal,
        canonical,
        project
    )
    .fetch_all(db)
    .await?;
    if rows.len() == 1 {
        Ok(rows.pop())
    } else {
        Ok(None)
    }
}

pub(crate) async fn project_receipt(
    db: &mut PgConnection,
    row: CommandRow,
) -> Result<Receipt, Error> {
    let outcome =
        match crate::operations::row_by_command(db, &row.principal, &row.command_id).await? {
            Some(op) => ReceiptOutcome::Operation(crate::operations::project(db, op, &row).await?),
            None => ReceiptOutcome::Terminal(row.projection()?),
        };
    Ok(Receipt {
        command_id: row.command_id,
        outcome,
    })
}

pub(crate) async fn save_terminal(
    db: &mut PgConnection,
    principal: &str,
    id: &str,
    terminal: &Terminal,
    protected: i32,
) -> Result<(), Error> {
    let (state, code, body) = match terminal {
        Terminal::Success(body) => ("succeeded", None, Some(body)),
        Terminal::Failure { code, body } => ("failed", Some(code.as_str()), body.as_ref()),
    };
    let (inline, payload) = body.map(ReceiptBody::split).unwrap_or_default();
    let changed = sqlx::query!(
        "WITH terminal AS (SELECT clock_timestamp() AS now)
         UPDATE checklist.commands
         SET state = $3, outcome_code = $4, result = $5, payload_id = $6,
             terminal_at = terminal.now, replay_until = terminal.now + interval '30 days',
             semantic_committed = ($3 = 'succeeded'), protected_refcount = $7
         FROM terminal
         WHERE principal = $1 AND command_id = $2 AND state = 'accepted'",
        principal,
        id,
        state,
        code,
        inline,
        payload,
        protected
    )
    .execute(db)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(crate) async fn lock_removal(
    db: &mut PgConnection,
    scope: RemovalScope,
    project: Option<&str>,
    exclusive: bool,
) -> Result<i64, Error> {
    let epoch = match (scope, exclusive) {
        (RemovalScope::Store, false) => {
            sqlx::query_scalar!("SELECT epoch FROM checklist.store_removal_fence FOR SHARE")
                .fetch_one(db)
                .await?
        }
        (RemovalScope::Store, true) => {
            sqlx::query_scalar!("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
                .fetch_one(db)
                .await?
        }
        (RemovalScope::Project, false) => sqlx::query_scalar!(
            "SELECT epoch FROM checklist.project_removal_fences WHERE project_id = $1 FOR SHARE",
            project.ok_or(Error::InvalidInput)?
        )
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?,
        (RemovalScope::Project, true) => sqlx::query_scalar!(
            "SELECT epoch FROM checklist.project_removal_fences WHERE project_id = $1 FOR UPDATE",
            project.ok_or(Error::InvalidInput)?
        )
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?,
    };
    Ok(epoch)
}

/// A removal advances the store and affected project epochs. Acquire both in
/// that order before credentials, commands or content rows are locked.
pub(crate) async fn lock_publication(
    db: &mut PgConnection,
    scope: RemovalScope,
    project: Option<&str>,
    removing: bool,
) -> Result<i64, Error> {
    if !removing {
        return lock_removal(db, scope, project, false).await;
    }
    let store_epoch = lock_removal(db, RemovalScope::Store, None, true).await?;
    let project_epoch = match project {
        Some(id) => Some(lock_removal(db, RemovalScope::Project, Some(id), true).await?),
        None => None,
    };
    match scope {
        RemovalScope::Store => Ok(store_epoch),
        RemovalScope::Project => project_epoch.ok_or(Error::InvalidInput),
    }
}

pub(super) fn legacy_status(row: CommandRow) -> Result<Receipt, Error> {
    if row.expired {
        return Err(Error::ResultExpired);
    }
    Ok(Receipt {
        command_id: row.command_id,
        outcome: ReceiptOutcome::HistoricalStatus { state: row.state },
    })
}

pub(super) async fn probe_command_state(
    db: &mut PgConnection,
    principal: &str,
    canonical: &str,
    id: CommandId,
) -> Result<(bool, bool), Error> {
    Ok(sqlx::query_as::<_, (bool, bool)>(
        "SELECT EXISTS (SELECT FROM checklist.commands WHERE principal = $1 AND command_id = $2),
                EXISTS (SELECT FROM checklist.legacy_command_ids WHERE command_id = $3)",
    )
    .bind(principal)
    .bind(canonical)
    .bind(id.as_uuid())
    .fetch_one(db)
    .await?)
}

#[derive(sqlx::FromRow)]
struct ProbeCommandRow {
    legacy: bool,
    principal: Option<String>,
    command_id: Option<String>,
    project_id: Option<String>,
    method: Option<String>,
    digest: Option<Vec<u8>>,
    legacy_digest: Option<String>,
    incarnation: Option<uuid::Uuid>,
    state: Option<String>,
    expired: Option<bool>,
    result: Option<serde_json::Value>,
    payload_id: Option<uuid::Uuid>,
    outcome_code: Option<String>,
}

impl ProbeCommandRow {
    fn into_result(self) -> Result<(bool, Option<CommandRow>), Error> {
        if self.legacy {
            return Ok((true, None));
        }
        let Some(principal) = self.principal else {
            return Ok((false, None));
        };
        Ok((
            false,
            Some(CommandRow {
                principal,
                command_id: self.command_id.ok_or(Error::Conflict)?,
                project_id: self.project_id,
                method: self.method,
                digest: self.digest,
                legacy_digest: self.legacy_digest,
                incarnation: self.incarnation,
                state: self.state.ok_or(Error::Conflict)?,
                expired: self.expired.ok_or(Error::Conflict)?,
                result: self.result,
                payload_id: self.payload_id,
                outcome_code: self.outcome_code,
            }),
        ))
    }
}

pub(super) async fn probe_legacy_and_command_row(
    db: &mut PgConnection,
    principal: &str,
    canonical: &str,
    id: CommandId,
) -> Result<(bool, Option<CommandRow>), Error> {
    let row: ProbeCommandRow = sqlx::query_as(
        "WITH legacy AS (
             SELECT EXISTS (SELECT FROM checklist.legacy_command_ids WHERE command_id = $3) AS reserved
         ), existing AS (
             SELECT principal::text AS principal, command_id::text AS command_id,
                    project_id::text AS project_id, method, digest::bytea AS digest,
                    legacy_digest, incarnation, state,
                    (state = 'expired' OR COALESCE(replay_until <= clock_timestamp()
                        AND protected_refcount = 0, false)) AS expired,
                    result::jsonb AS result, payload_id, outcome_code
             FROM checklist.commands
             WHERE NOT (SELECT reserved FROM legacy)
               AND principal = $1 AND command_id = $2 AND receipt_kind = 'command'
             FOR UPDATE
         )
         SELECT legacy.reserved AS legacy,
                e.principal, e.command_id, e.project_id, e.method, e.digest,
                e.legacy_digest, e.incarnation, e.state, e.expired,
                e.result, e.payload_id, e.outcome_code
         FROM legacy
         LEFT JOIN existing e ON true",
    )
    .bind(principal)
    .bind(canonical)
    .bind(id.as_uuid())
    .fetch_one(db)
    .await?;
    row.into_result()
}
