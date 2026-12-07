mod inspection;

use super::{Error, PgConnection, ReadError, Value, WorkspaceCursorKey, json};
use checklist_domain::identity::Digest;
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::Identity;
use std::collections::BTreeMap;

const PAGE_ROWS: usize = 50;
// Leave room in the ordinary HTTP response for the cursor, collection names
// and the response envelope. A record is never split between pages.
const PAGE_BYTES: usize = 240 * 1024;

#[derive(sqlx::FromRow)]
struct Row {
    basis: String,
    family: String,
    record_id: String,
    occurred: String,
    data: Value,
}

pub struct TicketHistory<'a> {
    pub project: &'a str,
    pub task: &'a str,
    pub args: &'a Value,
    pub binding: Value,
}

impl TicketHistory<'_> {
    pub fn cursor_key(admission: &AdmissionKey, identity: Identity) -> WorkspaceCursorKey {
        let seed =
            admission.mint_observation(identity, "checklist:owner-ticket-context:cursor-key:v1");
        let digest = Digest::hash(seed.proof().as_bytes());
        WorkspaceCursorKey::new(1, digest.as_bytes().try_into().expect("SHA-256 key length"))
    }
}

pub async fn extend_ticket_history(
    db: &mut PgConnection,
    key: &WorkspaceCursorKey,
    input: TicketHistory<'_>,
    result: &mut Value,
) -> Result<(), ReadError> {
    let revision = result["task"]["revision"].as_i64().ok_or(Error::Conflict)?;
    if let Some(expected) = input.args.get("expected_revision")
        && expected.as_i64() != Some(revision)
    {
        return Err(Error::CursorReset.into());
    }
    let binding = json!([input.binding, input.project, input.task, revision]);
    if input.args.get("inspection_manifest_id").is_some() {
        return inspection::page(db, key, &input, &binding, result).await;
    }
    let scope = key.scope(&binding, "owner-ticket-context", PAGE_ROWS)?;
    let token = input.args["history_cursor"].as_str();
    let boundary = token.map(|token| key.open(&scope, token)).transpose()?;
    let position = boundary
        .as_ref()
        .map(|b| serde_json::from_str::<(String, String)>(&b.after.2))
        .transpose()
        .map_err(|_| Error::CursorReset)?;
    let after = boundary
        .as_ref()
        .zip(position.as_ref())
        .map(|(b, (family, id))| (b.after.1.as_str(), family.as_str(), id.as_str()));
    let mut rows = load(db, input.project, input.task, after).await?;
    let basis = rows.first().map(|row| row.basis.clone());
    if boundary.is_some_and(|b| Some(b.snapshot.as_str()) != basis.as_deref()) {
        return Err(Error::CursorReset.into());
    }
    let budget = PAGE_BYTES.saturating_sub(serialized_size(result)?);
    for row in rows.iter_mut().filter(|row| row.family == "manifests") {
        inspection::inline(db, &input, &mut row.data, budget).await?;
    }
    let page = collect_page(rows, budget)?;
    result["collections"] = json!(page.collections);
    result["has_more_records"] = json!(page.has_more);
    result["next_history_cursor"] = if page.has_more {
        let last = page.last.ok_or(Error::Conflict)?;
        let position = json!([last.0, last.1]).to_string();
        json!(key.seal(&scope, (0, last.2, position), basis.ok_or(Error::Conflict)?)?)
    } else {
        Value::Null
    };
    Ok(())
}

async fn load(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    after: Option<(&str, &str, &str)>,
) -> Result<Vec<Row>, ReadError> {
    Ok(sqlx::query_as(include_str!("ticket_history.sql"))
        .bind(project)
        .bind(task)
        .bind(after.map(|(occurred, _, _)| occurred))
        .bind(after.map(|(_, family, _)| family))
        .bind(after.map(|(_, _, id)| id))
        .bind(PAGE_ROWS as i64 + 1)
        .fetch_all(db)
        .await?)
}

struct Page {
    collections: BTreeMap<String, Vec<Value>>,
    has_more: bool,
    last: Option<(String, String, String)>,
}

fn collect_page(rows: Vec<Row>, budget: usize) -> Result<Page, ReadError> {
    let mut collections = BTreeMap::<String, Vec<Value>>::new();
    let mut last = None;
    let mut size = 0;
    let mut has_more = false;
    for (index, row) in rows.into_iter().enumerate() {
        size += serialized_size(&row.data)?;
        if index == 0 && size > budget {
            return Err(ReadError::Rule(
                "TICKET_CONTEXT_RECORD_TOO_LARGE",
                Value::Null,
            ));
        }
        if index == PAGE_ROWS || size > budget {
            has_more = true;
            break;
        }
        collections
            .entry(row.family.clone())
            .or_default()
            .push(row.data);
        last = Some((row.family, row.record_id, row.occurred));
    }
    Ok(Page {
        collections,
        has_more,
        last,
    })
}

fn serialized_size(data: &Value) -> Result<usize, Error> {
    Ok(serde_json::to_vec(data).map_err(|_| Error::Conflict)?.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(count: usize) -> Vec<Row> {
        (0..count)
            .map(|index| Row {
                basis: "basis".to_owned(),
                family: "attempts".to_owned(),
                record_id: index.to_string(),
                occurred: "2026-12-06 19:30:00+00".to_owned(),
                data: json!({"id":index}),
            })
            .collect()
    }

    #[test]
    fn owner_history_row_and_byte_boundaries_keep_last_emitted_record() {
        let page = collect_page(rows(51), PAGE_BYTES).unwrap();
        assert_eq!(page.collections["attempts"].len(), 50);
        assert_eq!(page.last.unwrap().1, "49");
        assert!(page.has_more);

        let page = collect_page(rows(3), 16).unwrap();
        assert_eq!(page.collections["attempts"].len(), 2);
        assert_eq!(page.last.unwrap().1, "1");
        assert!(page.has_more);
        assert!(!collect_page(rows(2), 16).unwrap().has_more);
        assert!(matches!(
            collect_page(rows(1), 7),
            Err(ReadError::Rule("TICKET_CONTEXT_RECORD_TOO_LARGE", _))
        ));
    }
}
