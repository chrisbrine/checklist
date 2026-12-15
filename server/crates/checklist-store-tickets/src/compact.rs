//! The compact `task_list` row (CL-639): enough to choose, cite and claim a ticket.
//! A full row's brief, acceptance, tags and prerequisite edges stay in `detail_level=full`,
//! `task_get` and `task_context`.

use serde_json::{Value, json};

/// The full-row fields that a compact row keeps. `prerequisite_blockers` only feeds the
/// concise `blockers`; a compact row never carries the full edges.
pub const FIELDS: [&str; 11] = [
    "id",
    "key",
    "revision",
    "title",
    "status_name",
    "status_category",
    "priority",
    "effective_readiness",
    "pickup_eligible",
    "epic_id",
    "prerequisite_blockers",
];

/// The most concise blockers one compact row lists.
const BLOCKER_LIMIT: usize = 5;

/// The fields of a concise blocker. A resolved prerequisite has its ID, display key and
/// status; an unresolved one has only its `legacy_reference`.
const BLOCKER_FIELDS: [&str; 4] = ["task_id", "key", "status_name", "legacy_reference"];

/// Replace a row's full `prerequisite_blockers` with concise `blockers`, present only when
/// the ticket is blocked. More than `BLOCKER_LIMIT` blockers set `blockers_truncated` and
/// `blocker_count`.
pub fn compact_row(row: &mut Value) {
    let Some(fields) = row.as_object_mut() else {
        return;
    };
    let blockers = match fields.remove("prerequisite_blockers") {
        Some(Value::Array(blockers)) => blockers,
        _ => Vec::new(),
    };
    if blockers.is_empty() {
        return;
    }
    let concise: Vec<Value> = blockers.iter().take(BLOCKER_LIMIT).map(concise).collect();
    fields.insert("blockers".into(), json!(concise));
    if blockers.len() > BLOCKER_LIMIT {
        fields.insert("blockers_truncated".into(), json!(true));
        fields.insert("blocker_count".into(), json!(blockers.len()));
    }
}

fn concise(edge: &Value) -> Value {
    let fields = BLOCKER_FIELDS
        .iter()
        .filter_map(|&field| Some((field.to_owned(), edge.get(field).filter(|v| !v.is_null())?)))
        .map(|(field, value)| (field, value.clone()));
    Value::Object(fields.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge(n: usize) -> Value {
        json!({"task_id":format!("t{n}"),"key":format!("EX-{n}"),"status_name":"Queued",
            "title":"A long prerequisite title","reason":"Prerequisite must be Done.",
            "relation_id":format!("r{n}"),"required":true,"satisfied":false})
    }

    #[test]
    fn blockers_are_concise_present_only_when_blocked_and_flag_truncation() {
        let mut open = json!({"id":"a","prerequisite_blockers":[]});
        compact_row(&mut open);
        assert_eq!(open, json!({"id":"a"}));
        let mut blocked = json!({"id":"b","prerequisite_blockers":[edge(1)]});
        compact_row(&mut blocked);
        assert_eq!(
            blocked,
            json!({"id":"b","blockers":[{"task_id":"t1","key":"EX-1","status_name":"Queued"}]})
        );
        let unresolved = json!({"resolved":false,"satisfied":false,"required":true,
            "legacy_reference":"OLD-7","reason":"Unresolved prerequisite: OLD-7."});
        let mut legacy = json!({"id":"d","prerequisite_blockers":[unresolved]});
        compact_row(&mut legacy);
        assert_eq!(legacy["blockers"], json!([{"legacy_reference":"OLD-7"}]));
        let many: Vec<_> = (0..BLOCKER_LIMIT + 2).map(edge).collect();
        let mut truncated = json!({"id":"c","prerequisite_blockers":many});
        compact_row(&mut truncated);
        assert_eq!(
            truncated["blockers"].as_array().unwrap().len(),
            BLOCKER_LIMIT
        );
        assert_eq!(truncated["blockers"][0]["key"], "EX-0");
        assert_eq!(truncated["blockers_truncated"], true);
        assert_eq!(truncated["blocker_count"], BLOCKER_LIMIT + 2);
    }
}
