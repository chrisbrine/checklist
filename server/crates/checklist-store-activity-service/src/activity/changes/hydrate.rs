//! Project-scoped message and subject hydration for retained `changes_list` candidates (CL-716).

use super::classify::classify_kind;
use super::queries::RawEvent;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub(super) type RecordKey = (String, String);

#[derive(Clone, Copy, Debug)]
pub(super) struct Viewer<'a> {
    pub(super) owner: bool,
    pub(super) session: &'a str,
    pub(super) generation: i64,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub(super) struct MessageMeta {
    pub(super) id: String,
    pub(super) origin: String,
    pub(super) kind: String,
    pub(super) requires_action: bool,
    pub(super) task_id: Option<String>,
    pub(super) triage_id: Option<String>,
    pub(super) body_excerpt: String,
}

#[derive(sqlx::FromRow)]
struct ProjectMessageRow {
    project_id: String,
    #[sqlx(flatten)]
    meta: MessageMeta,
}

#[derive(Default)]
pub(super) struct HydratedContext {
    pub(super) messages: BTreeMap<RecordKey, MessageMeta>,
    pub(super) tasks: BTreeMap<RecordKey, Value>,
    pub(super) triages: BTreeMap<RecordKey, Value>,
}

impl HydratedContext {
    pub(super) fn lookup_message(&self, row: &RawEvent) -> Option<&MessageMeta> {
        let primary = (row.project_id.clone(), row.entity_id.clone());
        self.messages.get(&primary).or_else(|| {
            row.payload["message_id"]
                .as_str()
                .and_then(|id| self.messages.get(&(row.project_id.clone(), id.to_owned())))
        })
    }

    pub(super) fn resolve_subject(
        &self,
        row: &RawEvent,
        msg: Option<&MessageMeta>,
        scope: &BTreeMap<RecordKey, Value>,
    ) -> Value {
        let (target_id, found) = self.lookup_subject(row, msg, scope);
        found.cloned().unwrap_or_else(|| {
            let k = row.entity_kind.as_str();
            json!({"kind": if k.is_empty() { "entity" } else { k }, "id": target_id, "project_id": row.project_id})
        })
    }

    fn lookup_subject<'a>(
        &'a self,
        row: &'a RawEvent,
        msg: Option<&'a MessageMeta>,
        scope: &'a BTreeMap<RecordKey, Value>,
    ) -> (&'a str, Option<&'a Value>) {
        let get = |m: &'a BTreeMap<RecordKey, Value>, id: &str, kind: &str| {
            let k = (row.project_id.clone(), id.to_owned());
            m.get(&k)
                .or_else(|| scope.get(&k).filter(|v| v["kind"] == kind))
        };
        if let Some(tid) = msg
            .and_then(|m| m.task_id.as_deref())
            .or_else(|| row.payload["task_id"].as_str())
        {
            return (tid, get(&self.tasks, tid, "task"));
        }
        if let Some(trid) = msg
            .and_then(|m| m.triage_id.as_deref())
            .or_else(|| row.payload["triage_id"].as_str())
        {
            return (trid, get(&self.triages, trid, "triage"));
        }
        let id = row.entity_id.as_str();
        let hit = match row.entity_kind.as_str() {
            "triage" | "group" => get(&self.triages, id, "triage"),
            "task" | "ticket" => get(&self.tasks, id, "task"),
            _ => get(&self.tasks, id, "task").or_else(|| get(&self.triages, id, "triage")),
        };
        (id, hit)
    }
}

/// Load message and subject metadata only for retained meaningful candidates,
/// keyed strictly by `(project_id, record_id)`.
pub(super) async fn hydrate_retained(
    db: &mut PgConnection,
    rows: &[RawEvent],
    scope: &BTreeMap<RecordKey, Value>,
    viewer: Viewer<'_>,
) -> Result<HydratedContext, ReadError> {
    let (mut msgs, mut tasks, mut triages) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for row in rows {
        collect_row_keys(row, &mut msgs, &mut tasks, &mut triages);
    }
    let mut ctx = HydratedContext::default();
    if !msgs.is_empty() {
        let (p, ids): (Vec<_>, Vec<_>) = msgs.into_iter().unzip();
        let found: Vec<ProjectMessageRow> = sqlx::query_as(HYDRATE_MESSAGES_SQL)
            .bind(&p)
            .bind(&ids)
            .bind(viewer.owner)
            .bind(viewer.session)
            .bind(viewer.generation)
            .fetch_all(&mut *db)
            .await?;
        for row in found {
            put(&mut tasks, &row.project_id, row.meta.task_id.as_deref());
            put(&mut triages, &row.project_id, row.meta.triage_id.as_deref());
            ctx.messages
                .insert((row.project_id, row.meta.id.clone()), row.meta);
        }
    }
    tasks.retain(|k| scope.get(k).is_none_or(|v| v["kind"] != "task"));
    triages.retain(|k| scope.get(k).is_none_or(|v| v["kind"] != "triage"));
    if !tasks.is_empty() {
        let (p, ids): (Vec<_>, Vec<_>) = tasks.into_iter().unzip();
        let found: Vec<(String, String, Value)> = sqlx::query_as(HYDRATE_TICKETS_SQL)
            .bind(&p)
            .bind(&ids)
            .fetch_all(&mut *db)
            .await?;
        ctx.tasks
            .extend(found.into_iter().map(|(a, b, v)| ((a, b), v)));
    }
    if !triages.is_empty() {
        let (p, ids): (Vec<_>, Vec<_>) = triages.into_iter().unzip();
        let found: Vec<(String, String, Value)> = sqlx::query_as(HYDRATE_TRIAGES_SQL)
            .bind(&p)
            .bind(&ids)
            .fetch_all(&mut *db)
            .await?;
        ctx.triages
            .extend(found.into_iter().map(|(a, b, v)| ((a, b), v)));
    }
    Ok(ctx)
}

pub(super) fn collect_row_keys(
    row: &RawEvent,
    msgs: &mut BTreeSet<RecordKey>,
    tasks: &mut BTreeSet<RecordKey>,
    triages: &mut BTreeSet<RecordKey>,
) {
    if row.entity_kind == "project" {
        return;
    }
    let is_msg = row.entity_kind == "message" || row.kind == "message_saved";
    if !is_msg && classify_kind(row.kind.as_str(), &row.payload).is_none() {
        return;
    }
    let p = &row.project_id;
    if is_msg {
        put(msgs, p, Some(row.entity_id.as_str()));
        put(msgs, p, row.payload["message_id"].as_str());
    }
    let has_t = put(tasks, p, row.payload["task_id"].as_str());
    let has_tr = put(triages, p, row.payload["triage_id"].as_str());
    if !has_t && !has_tr && !is_msg {
        let id = Some(row.entity_id.as_str());
        if matches!(row.entity_kind.as_str(), "task" | "ticket" | "") {
            put(tasks, p, id);
        }
        if matches!(row.entity_kind.as_str(), "triage" | "group" | "") {
            put(triages, p, id);
        }
    }
}

fn put(set: &mut BTreeSet<RecordKey>, project: &str, id: Option<&str>) -> bool {
    let Some(id) = id.filter(|s| !s.is_empty()) else {
        return false;
    };
    set.insert((project.to_owned(), id.to_owned()));
    true
}

const HYDRATE_MESSAGES_SQL: &str = include_str!("sql/hydrate_messages.sql");
const HYDRATE_TICKETS_SQL: &str = include_str!("sql/hydrate_tickets.sql");
const HYDRATE_TRIAGES_SQL: &str = include_str!("sql/hydrate_triages.sql");
