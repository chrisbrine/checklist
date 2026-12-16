#[path = "ticket_context.rs"]
mod context;
mod inspection;

use super::{Error, PgConnection, ReadError, Value, WorkspaceCursorKey, json};
use checklist_domain::identity::Digest;
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::Identity;
use context::VISIBLE_MESSAGES;
pub use context::WorkerRead;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const PAGE_ROWS: usize = 50;
static HISTORY_SQL: OnceLock<String> = OnceLock::new();
// Leave room in the ordinary HTTP response for the cursor, collection names
// and the response envelope. A record is never split between pages.
const PAGE_BYTES: usize = 240 * 1024;

/// How a records page fits beside the rest of the response.
#[derive(Clone, Copy)]
enum Budget {
    /// The owner app reads a 256 KiB reply, so its records share the page
    /// budget with the context; a record that cannot fit refuses.
    Shared(usize),
    /// Worker transports carry far larger frames. The live and historical
    /// context is bounded separately, so the records keep their own budget
    /// and every page holds at least one record.
    Records(usize),
}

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
    pub worker: Option<&'a str>,
    pub binding: Value,
}

impl TicketHistory<'_> {
    pub fn binding(
        identity: Identity,
        subject: &checklist_store_identity::CredentialIdentity,
        grant: i64,
    ) -> Value {
        json!([
            identity.incarnation,
            subject.id,
            subject.principal,
            subject.generation,
            subject.epoch,
            grant
        ])
    }

    pub fn cursor_key(admission: &AdmissionKey, identity: Identity) -> WorkspaceCursorKey {
        let seed =
            admission.mint_observation(identity, "checklist:owner-ticket-context:cursor-key:v1");
        let digest = Digest::hash(seed.proof().as_bytes());
        WorkspaceCursorKey::new(1, digest.as_bytes().try_into().expect("SHA-256 key length"))
    }
}

/// Add a records page when the read asks for one (`records`), under this store's cursor key.
pub async fn extend_ticket_records(
    db: &mut PgConnection,
    (admission, identity, records): (&AdmissionKey, Identity, bool),
    input: TicketHistory<'_>,
    result: &mut Value,
) -> Result<(), ReadError> {
    if !records {
        return Ok(());
    }
    let key = TicketHistory::cursor_key(admission, identity);
    extend_ticket_history(db, &key, input, result).await
}

async fn extend_ticket_history(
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
        if input.worker.is_some() {
            return Err(Error::Unauthorized.into());
        }
        return inspection::page(db, key, &input, &binding, result).await;
    }
    let (scope, basis, mut rows) = window(db, key, &input, &binding).await?;
    let budget = if input.worker.is_some() {
        Budget::Records(PAGE_BYTES)
    } else {
        let budget = PAGE_BYTES.saturating_sub(serialized_size(result)?);
        hydrate_manifests(db, &input, &mut rows, budget).await?;
        Budget::Shared(budget)
    };
    let page = collect_page(rows, budget)?;
    result["has_more_records"] = json!(page.has_more);
    result["next_history_cursor"] = page.cursor(key, &scope, basis)?;
    page.project(input.worker.is_some(), result);
    Ok(())
}

async fn window(
    db: &mut PgConnection,
    key: &WorkspaceCursorKey,
    input: &TicketHistory<'_>,
    binding: &Value,
) -> Result<(Digest, Option<String>, Vec<Row>), ReadError> {
    let scope = if input.worker.is_some() {
        key.scope(
            &json!([binding, input.args["context_revision_id"]]),
            "worker-ticket-context",
            PAGE_ROWS,
        )?
    } else {
        key.scope(binding, "owner-ticket-context", PAGE_ROWS)?
    };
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
    let rows = load(db, input, after).await?;
    let basis = rows.first().map(|row| row.basis.clone());
    if boundary.is_some_and(|b| Some(b.snapshot.as_str()) != basis.as_deref()) {
        return Err(Error::CursorReset.into());
    }
    Ok((scope, basis, rows))
}

/// `ticket_history.sql` with its fragments expanded once.
fn history_sql() -> &'static str {
    HISTORY_SQL.get_or_init(|| {
        include_str!("ticket_history.sql")
            .replace("{visible_messages}", VISIBLE_MESSAGES)
            .replace(
                "{worker_records}",
                include_str!("ticket_history/worker_records.sql"),
            )
    })
}

async fn load(
    db: &mut PgConnection,
    input: &TicketHistory<'_>,
    after: Option<(&str, &str, &str)>,
) -> Result<Vec<Row>, ReadError> {
    Ok(sqlx::query_as(history_sql())
        .bind(input.project)
        .bind(input.task)
        .bind(input.worker)
        .bind(after.map(|(occurred, _, _)| occurred))
        .bind(after.map(|(_, family, _)| family))
        .bind(after.map(|(_, _, id)| id))
        .bind(PAGE_ROWS as i64 + 1)
        .fetch_all(db)
        .await?)
}

async fn hydrate_manifests(
    db: &mut PgConnection,
    input: &TicketHistory<'_>,
    rows: &mut [Row],
    budget: usize,
) -> Result<(), ReadError> {
    for row in rows.iter_mut().filter(|row| row.family == "manifests") {
        inspection::inline(db, input, &mut row.data, budget).await?;
    }
    Ok(())
}

struct Page {
    rows: Vec<Row>,
    has_more: bool,
}

impl Page {
    fn cursor(
        &self,
        key: &WorkspaceCursorKey,
        scope: &Digest,
        basis: Option<String>,
    ) -> Result<Value, Error> {
        if !self.has_more {
            return Ok(Value::Null);
        }
        let last = self.rows.last().ok_or(Error::Conflict)?;
        let position = json!([last.family, last.record_id]).to_string();
        Ok(json!(key.seal(
            scope,
            (0, last.occurred.clone(), position),
            basis.ok_or(Error::Conflict)?
        )?))
    }

    fn project(self, worker: bool, result: &mut Value) {
        if worker {
            result["records"] = json!(self.rows.into_iter().map(worker_record).collect::<Vec<_>>());
            return;
        }
        let mut collections = BTreeMap::<String, Vec<Value>>::new();
        for row in self.rows {
            collections.entry(row.family).or_default().push(row.data);
        }
        result["collections"] = json!(collections);
    }
}

fn worker_record(mut row: Row) -> Value {
    let kind = match row.family.as_str() {
        "batches" => "batch",
        "human_requests" => "request",
        name => name.trim_end_matches('s'),
    };
    row.data["record_type"] = json!(kind);
    row.data
}

fn collect_page(rows: Vec<Row>, budget: Budget) -> Result<Page, ReadError> {
    let mut page = Page {
        rows: Vec::new(),
        has_more: false,
    };
    let (limit, shared) = match budget {
        Budget::Shared(limit) => (limit, true),
        Budget::Records(limit) => (limit, false),
    };
    let mut size = 0;
    for row in rows {
        size += serialized_size(&row.data)?;
        let first = page.rows.is_empty();
        if shared && first && size > limit {
            return Err(ReadError::Rule(
                "TICKET_CONTEXT_RECORD_TOO_LARGE",
                Value::Null,
            ));
        }
        if page.rows.len() == PAGE_ROWS || (!first && size > limit) {
            page.has_more = true;
            break;
        }
        page.rows.push(row);
    }
    Ok(page)
}

fn serialized_size(data: &Value) -> Result<usize, Error> {
    Ok(serde_json::to_vec(data).map_err(|_| Error::Conflict)?.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_sql_is_built_once_with_every_fragment_expanded() {
        let sql = history_sql();
        assert!(std::ptr::eq(sql, history_sql()));
        assert!(!sql.contains("{visible_messages}") && !sql.contains("{worker_records}"));
        assert!(sql.contains(VISIBLE_MESSAGES));
        assert!(sql.contains(include_str!("ticket_history/worker_records.sql")));
    }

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
        let page = collect_page(rows(51), Budget::Shared(PAGE_BYTES)).unwrap();
        assert_eq!(page.rows.len(), 50);
        assert_eq!(page.rows.last().unwrap().record_id, "49");
        assert!(page.has_more);

        let page = collect_page(rows(3), Budget::Shared(16)).unwrap();
        assert_eq!(page.rows.len(), 2);
        assert_eq!(page.rows.last().unwrap().record_id, "1");
        assert!(page.has_more);
        assert!(!collect_page(rows(2), Budget::Shared(16)).unwrap().has_more);
        assert!(matches!(
            collect_page(rows(1), Budget::Shared(7)),
            Err(ReadError::Rule("TICKET_CONTEXT_RECORD_TOO_LARGE", _))
        ));
    }

    #[test]
    fn worker_records_page_always_advances_past_an_exhausted_budget() {
        let page = collect_page(rows(3), Budget::Records(0)).unwrap();
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0].record_id, "0");
        assert!(page.has_more);
        let page = collect_page(rows(1), Budget::Records(0)).unwrap();
        assert_eq!(page.rows.len(), 1);
        assert!(!page.has_more);
    }
}
