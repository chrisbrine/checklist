mod queries;

pub use checklist_domain::protocol::SourceFilter;
pub use queries::{external_sources_facet, external_sources_many, filter_tasks_by_source};

use crate::{queue_eligible, relations};
use checklist_domain::tickets::pickup_eligible;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectionFields {
    pub tags: bool,
    pub source: bool,
    pub prerequisites: bool,
    pub active_attention: bool,
    pub canonical_task_id: bool,
    pub status_reason: bool,
}

impl ProjectionFields {
    pub const ALL: Self = Self {
        tags: true,
        source: true,
        prerequisites: true,
        active_attention: true,
        canonical_task_id: true,
        status_reason: true,
    };

    pub fn from_selected(selected: &BTreeSet<String>) -> Self {
        if selected.is_empty() {
            return Self::ALL;
        }
        let has = |name: &str| selected.contains(name);
        let prereq_keys = [
            "prerequisites", "prerequisite_ids", "required_prerequisite_ids",
            "prerequisite_blockers", "prerequisites_satisfied", "blocked_reason",
            "pickup_eligible", "effective_readiness",
        ];
        Self {
            tags: has("tags") || has("tag_ids"),
            source: has("source"),
            prerequisites: prereq_keys.into_iter().any(has),
            active_attention: has("active_attention"),
            canonical_task_id: has("canonical_task_id"),
            status_reason: has("status_reason"),
        }
    }

    pub fn intersect(self, other: Self) -> Self {
        Self {
            tags: self.tags && other.tags,
            source: self.source && other.source,
            prerequisites: self.prerequisites && other.prerequisites,
            active_attention: self.active_attention && other.active_attention,
            canonical_task_id: self.canonical_task_id && other.canonical_task_id,
            status_reason: self.status_reason && other.status_reason,
        }
    }
}

#[derive(Default)]
struct Fetched {
    tags: HashMap<String, Vec<Value>>,
    prereqs: HashMap<String, Vec<Value>>,
    attention: HashSet<String>,
    canonicals: HashMap<String, String>,
    reasons: HashMap<String, Value>,
    sources: HashMap<String, Value>,
}

pub async fn project_many(
    db: &mut PgConnection,
    p: &str,
    mut tasks: Vec<Value>,
    fields: ProjectionFields,
) -> Result<Vec<Value>, Error> {
    if tasks.is_empty() {
        return Ok(tasks);
    }
    let ids = tasks.iter().map(|task| task["id"].as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>().ok_or(Error::Conflict)?;
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut fetched = fetch_sections(db, p, &tasks, &id_refs, fields).await?;
    for (task, id) in tasks.iter_mut().zip(ids.iter()) {
        apply_projection(task, id, fields, &mut fetched)?;
    }
    Ok(tasks)
}

async fn fetch_sections(
    db: &mut PgConnection, p: &str, tasks: &[Value], ids: &[&str], fields: ProjectionFields,
) -> Result<Fetched, Error> {
    let matching = |keep: fn(&Value) -> bool| {
        tasks.iter().zip(ids).filter_map(|(t, id)| keep(t).then_some(*id)).collect::<Vec<_>>()
    };
    let attention = if fields.active_attention { matching(needs_triage_attention_check) } else { vec![] };
    let mut fetched = queries::metadata(db, p, ids, fields, &attention).await?;
    if fields.prerequisites {
        fetched.prereqs = relations::prerequisites_many(db, p, ids).await?;
    }
    if fields.canonical_task_id {
        let duplicates = matching(|t| !t["duplicate_of_task_id"].is_null());
        fetched.canonicals = relations::canonical_many(db, p, &duplicates).await?;
    }
    if fields.status_reason {
        fetched.reasons = queries::status_reason_many(db, p, tasks, ids).await?;
    }
    Ok(fetched)
}

fn needs_triage_attention_check(task: &Value) -> bool {
    task["active_attempt_id"].is_null()
        && task["status_category"].as_str().unwrap_or("unknown") != "active"
}

fn apply_projection(
    task: &mut Value,
    id: &str,
    fields: ProjectionFields,
    fetched: &mut Fetched,
) -> Result<(), Error> {
    let queue = queue_eligible(task);
    task["needs_epic"] =
        json!(task["purged"] != true && task["epic_id"].as_str().is_none_or(str::is_empty));
    task["queue_eligible"] = json!(queue);
    task["body"] = task["brief"].clone();
    if let Some(plan) = task.get("planned_assignee") {
        task["assignee"] = plan.clone();
    }
    if fields.tags {
        apply_tags(task, fetched.tags.remove(id).unwrap_or_default());
    }
    if fields.prerequisites {
        apply_prerequisites(task, queue, fetched.prereqs.remove(id).unwrap_or_default());
    }
    apply_status_and_links(task, id, fields, fetched)
}

fn apply_tags(task: &mut Value, tags: Vec<Value>) {
    if task.get("tag_ids").is_none() {
        task["tag_ids"] = json!(tags.iter().map(|tag| &tag["id"]).collect::<Vec<_>>());
    }
    task["tags"] = json!(tags);
}

fn apply_status_and_links(
    task: &mut Value,
    id: &str,
    fields: ProjectionFields,
    fetched: &mut Fetched,
) -> Result<(), Error> {
    if fields.active_attention {
        let active = !needs_triage_attention_check(task) || fetched.attention.contains(id);
        task["active_attention"] = json!(active);
    }
    if fields.canonical_task_id {
        let canonical = if task["duplicate_of_task_id"].is_null() {
            id.to_owned()
        } else {
            fetched.canonicals.remove(id).ok_or(Error::Conflict)?
        };
        task["canonical_task_id"] = json!(canonical);
    }
    if let Some(reason) = fetched.reasons.remove(id) {
        task["status_reason"] = reason;
    }
    if let Some(source) = fetched.sources.remove(id) {
        task["source"] = source;
    }
    Ok(())
}

fn apply_prerequisites(task: &mut Value, queue: bool, prerequisites: Vec<Value>) {
    let blockers: Vec<_> = prerequisites
        .iter()
        .filter(|edge| edge["required"] == true && edge["satisfied"] != true)
        .cloned()
        .collect();
    let blocked = !blockers.is_empty();
    let ready = task["readiness"].as_str().unwrap_or("draft");
    let category = task["status_category"].as_str().unwrap_or("unknown");
    let pickup = pickup_eligible(queue, ready, category, blocked);
    let effective = json!(if ready == "ready" && blocked { "blocked" } else { ready });
    task["pickup_eligible"] = json!(pickup);
    task["effective_readiness"] = effective;
    task["prerequisite_ids"] = json!(
        prerequisites
            .iter()
            .filter_map(|edge| edge["task_id"].as_str())
            .collect::<Vec<_>>()
    );
    task["required_prerequisite_ids"] = json!(
        prerequisites
            .iter()
            .filter(|edge| edge["required"] == true)
            .filter_map(|edge| edge["task_id"].as_str())
            .collect::<Vec<_>>()
    );
    task["prerequisites_satisfied"] = json!(!blocked);
    if blocked {
        task["blocked_reason"] = json!(
            blockers
                .iter()
                .filter_map(|row| row["reason"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    task["prerequisites"] = json!(prerequisites);
    task["prerequisite_blockers"] = json!(blockers);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn metadata_keeps_each_tickets_tag_order_and_source_separate_from_attention() {
        let source = json!({"provider_id":"example", "short_ref":"#7", "update_failed":true});
        let rows = vec![
            ("a".into(), Some(json!({"id":"z"})), None),
            ("a".into(), Some(json!({"id":"b"})), None),
            ("a".into(), None, Some(source)),
            ("b".into(), None, None),
        ];
        let fetched = queries::merge_rows(Fetched::default(), rows).unwrap();
        assert_eq!(fetched.tags["a"], [json!({"id":"z"}), json!({"id":"b"})]);
        assert_eq!(fetched.sources["a"]["short_ref"], "#7");
        assert_eq!(fetched.sources["a"]["update_failed"], true);
        assert_eq!(fetched.attention, HashSet::from(["b".to_owned()]));
        assert!(!fetched.tags.contains_key("b") && !fetched.sources.contains_key("b"));
    }

    #[test]
    fn metadata_enforces_the_tag_limit_per_ticket() {
        let tag = |id: &str| (id.to_owned(), Some(json!({"id":"tag"})), None);
        let mut rows = vec![tag("a"); 1000];
        rows.push(tag("b"));
        let fetched = queries::merge_rows(Fetched::default(), rows).unwrap();
        assert_eq!(fetched.tags["a"].len(), 1000);
        assert!(matches!(queries::merge_rows(fetched, vec![tag("a")]), Err(Error::Conflict)));
    }

    #[test]
    fn source_badges_require_a_requested_source_field() {
        let source = ProjectionFields::from_selected(&set(&["source"]));
        assert!(source.source && !source.tags && !source.active_attention);
        let slim = ProjectionFields::from_selected(&set(&["title"]));
        assert!(!source.intersect(slim).source);
    }

    #[test]
    fn projection_fields_gates_only_requested_sections() {
        assert_eq!(
            ProjectionFields::from_selected(&BTreeSet::new()),
            ProjectionFields::ALL
        );
        let slim =
            ProjectionFields::from_selected(&set(&["id", "key", "revision", "title", "status"]));
        assert_eq!(
            slim,
            ProjectionFields {
                tags: false,
                source: false,
                prerequisites: false,
                active_attention: false,
                canonical_task_id: false,
                status_reason: false,
            }
        );
        assert!(ProjectionFields::from_selected(&set(&["tag_ids"])).tags);
        assert!(ProjectionFields::from_selected(&set(&["effective_readiness"])).prerequisites);
        assert!(ProjectionFields::from_selected(&set(&["pickup_eligible"])).prerequisites);
        assert!(ProjectionFields::from_selected(&set(&["active_attention"])).active_attention);
        assert!(ProjectionFields::from_selected(&set(&["canonical_task_id"])).canonical_task_id);
        assert!(ProjectionFields::from_selected(&set(&["status_reason"])).status_reason);
        let summary = ProjectionFields { canonical_task_id: false, ..ProjectionFields::ALL };
        assert!(!summary.intersect(ProjectionFields::ALL).canonical_task_id);
        let ok = SourceFilter { source_provider: Some("github".into()), external_state: Some("open".into()) };
        assert!(ok.is_active() && ok.is_valid());
        assert!(SourceFilter { source_provider: Some("none".into()), external_state: None }.is_valid());
        assert!(!SourceFilter { source_provider: Some("Bad Slug!".into()), external_state: None }.is_valid());
        assert!(!SourceFilter { source_provider: None, external_state: Some("bogus".into()) }.is_valid());
    }
}
