use crate::{
    db::Ticket,
    graph::{Ids, Requirements, affected, remaining},
};
use checklist_store_projects::effective_policy;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) struct Scenario<'a> {
    pub selected: Ids,
    pub possible: Ids,
    pub requirements: Requirements,
    pub policy: &'a Value,
    pub provider: Option<String>,
    pub capacity: bool,
    pub reservations: BTreeMap<String, String>,
    pub waiting: Ids,
}

impl Scenario<'_> {
    fn permitted(&self, t: &Ticket) -> bool {
        let Some(provider) = &self.provider else {
            return false;
        };
        let policy = effective_policy(self.policy, &t.kind);
        [
            &policy["allowed_providers"],
            &policy["roles"]["implementer"]["providers"],
        ]
        .iter()
        .all(|set| {
            set.as_array()
                .is_some_and(|a| a.iter().any(|v| v == provider))
        })
    }

    fn blockers(&self, t: &Ticket) -> Vec<&'static str> {
        let scope = self.reservations.get(&t.id).map(String::as_str);
        [
            (t.status != "queued", "not_queued"),
            (t.readiness != "ready", "not_ready"),
            (t.held, "already_claimed"),
            (t.human, "owner_assignment"),
            (t.reviewing, "open_review"),
            (holds(t).next().is_some(), "owner_request"),
            (!self.capacity, "concurrency_limit"),
            (!self.permitted(t), "caller_not_eligible"),
            (scope == Some("conflicting"), "reservation_conflict"),
            (
                !matches!(scope, Some("confirmed_safe" | "conflicting")),
                "unknown_scope",
            ),
        ]
        .into_iter()
        .filter_map(|(applies, name)| applies.then_some(name))
        .collect()
    }

    fn decision_impact(&self, t: &Ticket) -> Value {
        let mut row = identity(t);
        let count = holds(t).count();
        row["pending_decisions"] = Value::Array(
            holds(t)
                .map(|r| {
                    json!({
                        "id":r["id"],"revision":r["revision"],"snoozed":r["snoozed"],
                        "other_holds":count-1,"review_still_open":t.reviewing,
                        "completes_ticket":false
                    })
                })
                .collect(),
        );
        row["informational_requests"] = json!(t.requests.as_array().map_or(0, Vec::len) - count);
        row["assumption_possible"] = json!(self.possible.contains(&t.id));
        row["remaining_required"] = json!(remaining(&self.requirements, &t.id, &self.possible));
        row
    }

    fn direct(&self, t: &Ticket) -> Value {
        let mut row = identity(t);
        let unmet = remaining(&self.requirements, &t.id, &self.possible);
        let mut blockers = self.blockers(t);
        if !unmet.is_empty() {
            blockers.push("required_prerequisites");
        }
        row["dependency_clear"] = json!(unmet.is_empty());
        row["remaining_required"] = Value::Array(unmet);
        row["blockers"] = json!(blockers);
        row["pickup_candidate"] = json!(blockers.is_empty());
        row["advisory_wait"] = json!(self.waiting.contains(&t.id));
        row
    }

    pub(crate) fn render(&self, rows: &[Ticket]) -> Value {
        let (roots, others): (Vec<_>, Vec<_>) =
            rows.iter().partition(|t| self.selected.contains(&t.id));
        let inputs: Vec<_> = roots.into_iter().map(|t| self.decision_impact(t)).collect();
        let direct: Vec<_> = others
            .into_iter()
            .filter(|t| !matches!(t.status.as_str(), "done" | "canceled"))
            .filter(|t| affected(&self.requirements, &t.id, &self.possible))
            .map(|t| self.direct(t))
            .collect();
        json!({
            "complete":true,"grants_authority":false,"requires_fresh_claim":true,"file_access_verified":false,
            "assumed_done":self.possible,"inputs":inputs,
            "dependency_clear_count":direct.iter().filter(|v|v["dependency_clear"]==true).count(),
            "pickup_candidate_count":direct.iter().filter(|v|v["pickup_candidate"]==true).count(),
            "direct":direct
        })
    }
}

fn identity(t: &Ticket) -> Value {
    json!({"task_id":t.id,"key":t.key,"revision":t.revision,"epic_id":t.epic_id,
        "priority":t.priority,"status":t.status})
}

fn holds(t: &Ticket) -> impl Iterator<Item = &Value> {
    t.requests
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["blocking"] == true)
}
