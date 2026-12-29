//! Batched context loading for write-back outbox delivery (`CL-997`).

use std::collections::{BTreeMap, BTreeSet};

use sqlx::{FromRow, PgConnection};

use crate::connections::{conn_columns, decode_credential_storage};
use crate::error::IntegrationStoreError;
use crate::items::item_columns;
use crate::links::link_columns;
use crate::types::{
    ConnectionRecord, CredentialStorage, ExternalItemRecord, IntegrationActionRecord,
    IntegrationLinkRecord,
};

#[derive(Clone, Debug, Default)]
pub struct ActionContextBatch {
    pub links: BTreeMap<String, IntegrationLinkRecord>,
    pub connections: BTreeMap<String, (ConnectionRecord, Option<CredentialStorage>)>,
    pub items: BTreeMap<String, ExternalItemRecord>,
}

#[derive(FromRow)]
struct ConnWithCred {
    #[sqlx(flatten)]
    conn: ConnectionRecord,
    credential_ciphertext: Option<Vec<u8>>,
    credential_key_version: Option<i16>,
    credential_vault_secret_name: Option<String>,
}

pub async fn load_action_contexts(
    db: &mut PgConnection,
    actions: &[IntegrationActionRecord],
) -> Result<ActionContextBatch, IntegrationStoreError> {
    if actions.is_empty() {
        return Ok(ActionContextBatch::default());
    }
    let link_ids = unique_ids(actions.iter().map(|a| a.link_id.as_str()));
    let conn_ids = unique_ids(actions.iter().map(|a| a.connection_id.as_str()));
    let item_ids = unique_ids(actions.iter().map(|a| a.external_item_id.as_str()));
    let link_rows = sqlx::query_as::<_, IntegrationLinkRecord>(concat!(
        "SELECT ",
        link_columns!(),
        " FROM checklist.integration_links WHERE id = ANY($1)"
    ))
    .bind(&link_ids)
    .fetch_all(&mut *db)
    .await?;
    let conn_rows = sqlx::query_as::<_, ConnWithCred>(concat!(
        "SELECT ",
        conn_columns!(),
        ", credential_ciphertext, credential_key_version, vault_secret_name AS credential_vault_secret_name
         FROM checklist.integration_connections WHERE id = ANY($1)"
    ))
    .bind(&conn_ids)
    .fetch_all(&mut *db)
    .await?;
    let item_rows = sqlx::query_as::<_, ExternalItemRecord>(concat!(
        "SELECT ",
        item_columns!(),
        " FROM checklist.external_items WHERE id = ANY($1)"
    ))
    .bind(&item_ids)
    .fetch_all(&mut *db)
    .await?;
    let mut connections = BTreeMap::new();
    for r in conn_rows {
        let cred = decode_credential_storage(
            r.credential_ciphertext,
            r.credential_key_version,
            r.credential_vault_secret_name,
        )?;
        connections.insert(r.conn.id.clone(), (r.conn, cred));
    }
    Ok(ActionContextBatch {
        links: link_rows.into_iter().map(|r| (r.id.clone(), r)).collect(),
        connections,
        items: item_rows.into_iter().map(|r| (r.id.clone(), r)).collect(),
    })
}

fn unique_ids<'a>(iter: impl Iterator<Item = &'a str>) -> Vec<String> {
    iter.collect::<BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect()
}
