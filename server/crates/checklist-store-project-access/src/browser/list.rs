//! The browser project list, paged by bytes so a reader with up to
//! `MAX_PROJECTS` projects reads every one instead of being refused (CL-592).

use super::browser_protocol::PROJECT_PAGE_BYTES;
use checklist_domain::{
    browser_write::BrowserAction,
    identity::{BrowserCapability, Digest},
};
use checklist_store_core::Error;
use checklist_store_identity_access::browser::BrowserRead;
use checklist_store_identity_service::activity::{Cursor, CursorKey};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

/// Which page of the list to read. A continuation cursor binds the reader's
/// authority and the whole ordered list, so a change between pages resets.
pub(super) struct ListPage<'a> {
    pub(super) key: &'a CursorKey,
    pub(super) binding: Value,
    pub(super) cursor: Option<&'a str>,
}

pub(super) async fn projects(
    db: &mut PgConnection,
    reader: &BrowserRead,
    (owner_writes, archived): (bool, bool),
    page: &ListPage<'_>,
) -> Result<Value, Error> {
    let rows = rows(db, reader, owner_writes, archived).await?;
    let start = match page.cursor {
        Some(token) => {
            let offset = cursor(db, page, archived, &rows).await?.open(token)?;
            usize::try_from(offset)
                .ok()
                .filter(|offset| (1..rows.len()).contains(offset))
                .ok_or(Error::CursorReset)?
        }
        None => 0,
    };
    let end = start + fitting(&rows[start..])?;
    let next = if end < rows.len() {
        Some(cursor(db, page, archived, &rows).await?.seal_stable(end as i64)?)
    } else {
        None
    };
    Ok(json!({
        "projects": &rows[start..end],
        "has_more": next.is_some(),
        "next_cursor": next,
    }))
}

/// How many leading rows fit one page; always at least one, since a single
/// row is far below the page budget.
fn fitting(rows: &[Value]) -> Result<usize, Error> {
    let mut used = 0;
    for (count, row) in rows.iter().enumerate() {
        used += serde_json::to_string(row)
            .map_err(|_| Error::Conflict)?
            .len()
            + 1;
        if used > PROJECT_PAGE_BYTES && count > 0 {
            return Ok(count);
        }
    }
    Ok(rows.len())
}

async fn cursor<'a>(
    db: &mut PgConnection,
    page: &ListPage<'a>,
    archived: bool,
    rows: &[Value],
) -> Result<Cursor<'a>, Error> {
    let now: i64 = sqlx::query_scalar("SELECT extract(epoch from statement_timestamp())::bigint")
        .fetch_one(db)
        .await?;
    let list = Digest::canonical(&rows).map_err(|_| Error::Conflict)?;
    let selector = if archived {
        json!(["archived", list.to_string()])
    } else {
        json!([list.to_string()])
    };
    Cursor::new(
        page.key,
        now,
        "browser-projects-v1",
        &page.binding,
        &selector,
    )
}

async fn rows(
    db: &mut PgConnection,
    reader: &BrowserRead,
    owner_writes: bool,
    archived: bool,
) -> Result<Vec<Value>, Error> {
    let grants: BTreeMap<_, _> = reader
        .grants()
        .iter()
        .filter(|grant| grant.project_archived == archived)
        .map(|grant| (grant.project_id.as_str(), grant.capabilities.as_slice()))
        .collect();
    if grants.is_empty() {
        return Ok(Vec::new());
    }
    let readable_tickets: Vec<_> = grants
        .iter()
        .filter(|(_, capabilities)| capabilities.contains(&BrowserCapability::TicketsRead))
        .map(|(id, _)| *id)
        .collect();
    let mut projects: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'selector','p1_' || pg_catalog.encode(pg_catalog.convert_to(id,'UTF8'),'hex'),
                'name',left(name,256),'tickets_readable',id=ANY($2::text[]))
         FROM checklist.projects WHERE id=ANY($1::text[]) AND archived=$3 ORDER BY name,id",
    )
    .bind(grants.keys().copied().collect::<Vec<_>>())
    .bind(readable_tickets)
    .bind(archived)
    .fetch_all(db)
    .await?;
    for item in &mut projects {
        let capabilities = item["id"]
            .as_str()
            .and_then(|id| grants.get(id))
            .copied()
            .unwrap_or_default();
        let mut actions: Vec<&str> = if archived {
            Vec::new()
        } else {
            BrowserAction::ALL
                .into_iter()
                .filter(|action| owner_writes && BrowserCapability::allows_write(capabilities, *action))
                .map(BrowserAction::method)
                .collect()
        };
        if owner_writes && !archived && !actions.is_empty() {
            actions.insert(0, checklist_domain::browser_write::ALL_WRITABLE_ACTION);
        }
        item["writable_actions"] = json!(actions);
    }
    Ok(projects)
}

#[cfg(test)]
mod tests {
    use super::{PROJECT_PAGE_BYTES, fitting};
    use serde_json::json;

    #[test]
    fn a_page_keeps_whole_rows_within_the_byte_budget() {
        let row = json!({"id": "p", "name": "n".repeat(1000)});
        let size = serde_json::to_string(&row).unwrap().len() + 1;
        let rows = vec![row; PROJECT_PAGE_BYTES / size + 5];
        let fit = fitting(&rows).unwrap();
        assert_eq!(fit, PROJECT_PAGE_BYTES / size);
        assert!(fit * size <= PROJECT_PAGE_BYTES);
        let huge = vec![json!({"name": "x".repeat(PROJECT_PAGE_BYTES)}); 2];
        assert_eq!(fitting(&huge).unwrap(), 1);
        assert_eq!(fitting(&[]).unwrap(), 0);
    }
}
