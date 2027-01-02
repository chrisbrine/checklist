//! Project the effect of selected completions without changing the authoritative edges.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub(crate) type Requirements = HashMap<String, Vec<Value>>;
pub(crate) type Ids = BTreeSet<String>;

fn open_edges<'a>(requirements: &'a Requirements, id: &str) -> impl Iterator<Item = &'a Value> {
    requirements
        .get(id)
        .into_iter()
        .flatten()
        .filter(|edge| edge["required"] != false && edge["satisfied"] != true)
}

fn cleared(edge: &Value, assumed: &Ids) -> bool {
    edge["state"] == "active"
        && edge["resolved"] == true
        && edge["trashed"] != true
        && edge["disposition"] != "superseded"
        && edge["task_id"]
            .as_str()
            .is_some_and(|id| assumed.contains(id))
}

/// A cycle or an unsatisfied prerequisite outside the selection cannot bootstrap itself.
/// Each pass adds at least one of at most ten inputs, or terminates.
pub(crate) fn possible(selected: &Ids, requirements: &Requirements) -> Ids {
    let mut assumed = Ids::new();
    loop {
        let before = assumed.len();
        let next: Ids = selected
            .iter()
            .filter(|id| open_edges(requirements, id).all(|edge| cleared(edge, &assumed)))
            .cloned()
            .collect();
        assumed.extend(next);
        if assumed.len() == before {
            return assumed;
        }
    }
}

pub(crate) fn remaining(requirements: &Requirements, id: &str, assumed: &Ids) -> Vec<Value> {
    let mut by_relation = BTreeMap::new();
    for edge in open_edges(requirements, id).filter(|e| !cleared(e, assumed)) {
        let label = edge["key"].as_str().unwrap_or("unresolved");
        let relation = edge["relation_id"].as_str().unwrap_or("");
        by_relation.insert(
            (label, relation),
            json!({
                "key":edge["key"], "relation_id":edge["relation_id"],
                "status":edge["status_category"], "resolved":edge["resolved"],
                "disposition":edge["disposition"], "trashed":edge["trashed"]
            }),
        );
    }
    by_relation.into_values().collect()
}

pub(crate) fn affected(requirements: &Requirements, id: &str, assumed: &Ids) -> bool {
    open_edges(requirements, id).any(|e| cleared(e, assumed))
}

#[cfg(test)]
mod tests;
