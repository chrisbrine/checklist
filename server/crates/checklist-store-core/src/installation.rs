use crate::{Error, begin_exclusive};
use sqlx::{PgConnection, PgPool, migrate::Migrator};
use uuid::Uuid;

const MIGRATION_TABLE: &str = "public._sqlx_migrations";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Identity {
    pub server_id: Uuid,
    pub incarnation: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitialMode {
    Importing,
    Writable,
}

impl InitialMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Importing => "importing",
            Self::Writable => "writable",
        }
    }
}

#[derive(Clone, Copy)]
pub enum Lane {
    Read,
    Snapshot,
    Write,
}

pub struct Installation {
    pub authority_epoch: i64,
    pub writable: bool,
}

/// Configure a SQLx migrator to track applied versions in `public._sqlx_migrations`.
/// The baseline changes `search_path` inside the migration transaction, so the
/// ledger table must be schema-qualified before running migrations.
pub fn configure_migrator(mut migrator: Migrator) -> Migrator {
    migrator.dangerous_set_table_name(MIGRATION_TABLE);
    migrator
}

/// Run the supplied forward migration ledger in numeric order.
pub async fn migrate(pool: &PgPool, migrator: &Migrator) -> Result<(), Error> {
    let mut connection = pool.acquire().await?;
    // SQLx holds a session advisory lock. Close the session even if a
    // migration fails or this future is cancelled before unlock.
    connection.close_on_drop();
    migrator
        .run_direct(None, &mut *connection, false)
        .await
        .map_err(Error::from)
}

/// Initialize only a store with no installation. The caller supplies its
/// independently recorded server and incarnation identities.
pub async fn initialize(pool: &PgPool, identity: Identity, mode: InitialMode) -> Result<(), Error> {
    let mut tx = begin_exclusive(pool).await?;
    sqlx::query!(
        "INSERT INTO checklist.installation (server_id, incarnation, admission_mode)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        identity.server_id,
        identity.incarnation,
        mode.as_str()
    )
    .execute(&mut *tx)
    .await?;
    check_identity(&mut tx, identity, None).await?;
    sqlx::query!("INSERT INTO checklist.store_removal_fence DEFAULT VALUES ON CONFLICT DO NOTHING")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn check_identity(
    db: &mut PgConnection,
    expected: Identity,
    lane: Option<Lane>,
) -> Result<Installation, Error> {
    let row = sqlx::query!(
        r#"SELECT server_id, incarnation, authority_epoch::bigint AS "authority_epoch!",
                  admission_mode, pg_is_in_recovery() AS "replica!",
                  (current_setting('transaction_read_only') = 'on') AS "read_only!",
                  EXISTS (SELECT FROM checklist.promotion_boundary WHERE promoted_at IS NULL)
                    AS "unpromoted!",
                  EXISTS (SELECT FROM checklist.events_default) AS "events_misplaced!"
           FROM checklist.installation"#
    )
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::ContinuityUnproved)?;
    if row.server_id != expected.server_id || row.incarnation != expected.incarnation || row.replica
    {
        return Err(Error::ContinuityUnproved);
    }
    let writable = row.admission_mode == "writable" && !row.unpromoted && !row.read_only;
    let allowed = match lane {
        None => true,
        Some(Lane::Read | Lane::Snapshot) => {
            matches!(row.admission_mode.as_str(), "writable" | "read_only")
        }
        Some(Lane::Write) => writable,
    };
    if !allowed || (lane.is_some() && row.events_misplaced) {
        return Err(Error::Fenced);
    }
    Ok(Installation {
        authority_epoch: row.authority_epoch,
        writable,
    })
}
