//! Triage header and member summary counts for `triage_overview` (CL-653, CL-821).

use super::super::db::{OverviewDb, OverviewMemberRow};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) struct MemberFlags {
    pub(super) is_active: bool,
    pub(super) is_waiting: bool,
    pub(super) returned: bool,
    pub(super) accepted: bool,
    pub(super) pickup_eligible: bool,
}

#[derive(Default)]
pub(in crate::work::overview) struct MemberSummaryCounts {
    pub(in crate::work::overview) ready: usize,
    pub(in crate::work::overview) draft: usize,
    pub(in crate::work::overview) active: usize,
    pub(in crate::work::overview) waiting: usize,
    pub(in crate::work::overview) in_review: usize,
    pub(in crate::work::overview) returned: usize,
    pub(in crate::work::overview) accepted: usize,
    pub(in crate::work::overview) blocked: usize,
    pub(in crate::work::overview) parked: usize,
    pub(in crate::work::overview) canceled: usize,
    pub(in crate::work::overview) done: usize,
    pub(in crate::work::overview) by_category: BTreeMap<String, usize>,
}

impl MemberSummaryCounts {
    pub(super) fn tally(&mut self, m: &OverviewMemberRow, f: &MemberFlags) {
        *self
            .by_category
            .entry(m.status_category.clone())
            .or_default() += 1;
        self.ready += usize::from(f.pickup_eligible);
        self.draft += usize::from(m.status_category == "queued" && m.readiness == "draft");
        self.active += usize::from(f.is_active);
        self.waiting += usize::from(f.is_waiting);
        self.in_review += usize::from(m.status_category == "review");
        self.returned += usize::from(f.returned);
        self.accepted += usize::from(f.accepted);
        match m.status_category.as_str() {
            "blocked" => self.blocked += 1,
            "parked" => self.parked += 1,
            "canceled" => self.canceled += 1,
            "done" => self.done += 1,
            _ => {}
        }
    }

    pub(in crate::work::overview) fn to_json(&self, total: usize) -> Value {
        json!({
            "total_members": total,
            "ready": self.ready,
            "draft": self.draft,
            "active": self.active,
            "waiting": self.waiting,
            "in_review": self.in_review,
            "returned": self.returned,
            "accepted": self.accepted,
            "blocked": self.blocked,
            "parked": self.parked,
            "canceled": self.canceled,
            "done": self.done,
            "by_status_category": self.by_category
        })
    }
}

pub(in crate::work::overview) fn build_triage_header(
    loaded: &OverviewDb,
    counts: &MemberSummaryCounts,
) -> Value {
    let orch = loaded.orchestrator.as_ref().map(|o| {
        let mut header = json!({
            "orchestration_id": o.id,
            "session_id": o.session_id,
            "provider": o.provider,
            "actor_display": o.actor_display,
            "binding_generation": o.binding_generation,
            "authorization_generation": o.authorization_generation,
            "session_current_authorization_generation": o.session_current_authorization_generation,
            "state": o.state,
            "started_at": o.started_at,
            "progress": o.progress,
            "connection_current": o.connection_current
        });
        if o.superseded_by_newer_session {
            header["superseded_by_newer_session"] = json!(true);
        }
        header
    });
    json!({
        "id": loaded.triage.id,
        "key": loaded.triage.key,
        "name": loaded.triage.name,
        "revision": loaded.triage.revision,
        "archived": loaded.triage.archived,
        "plan": loaded.orchestrator.is_none(),
        "purpose": loaded.triage.purpose,
        "orchestrator": orch,
        "policy_revision": loaded.triage.policy_revision,
        "member_count": loaded.members.len(),
        "members_truncated": loaded.members_truncated,
        "active_count": counts.active
    })
}
