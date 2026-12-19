//! The page of oversized record sources with their stored proofs (migration
//! 070234). The other proof reads and writes are in
//! `checklist_store_retention_effects::record_proofs`.

use super::PAGE;
use checklist_store_projects::Fault;
use checklist_store_retention_effects::record_proofs::{LargeRecord, SourceKey};
use sqlx::PgConnection;

/// One oversized record source resolved to its current record, with the
/// source's stored proof when one still binds to that record.
#[derive(sqlx::FromRow)]
pub(super) struct ProofRow {
    #[sqlx(flatten)]
    pub(super) record: LargeRecord,
    pub(super) version: Option<i16>,
    pub(super) fresh: bool,
    pub(super) fingerprint: Option<Vec<u8>>,
    pub(super) matched: Vec<String>,
    pub(super) proofs: i64,
}

pub(super) async fn page(db: &mut PgConnection, after: &SourceKey) -> Result<Vec<ProofRow>, Fault> {
    Ok(sqlx::query_as(include_str!("../large_record_refs.sql"))
        .bind(&after.0)
        .bind(&after.1)
        .bind(PAGE)
        .fetch_all(db)
        .await?)
}
