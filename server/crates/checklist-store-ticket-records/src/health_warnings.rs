//! Warning projection helpers for `TicketHealth` (CL-921).

use crate::format::{MAX_WARNINGS, unix_to_rfc3339};
use checklist_domain::protocol::dto::Reason;
use checklist_store_activity::{
    health::HealthFacts,
    health_state::{State, note_withheld},
};

fn push_warning(list: &mut Vec<Reason>, text: &str, at: Option<String>) {
    if list.len() < MAX_WARNINGS {
        list.push(Reason {
            text: text.to_owned(),
            actor: None,
            at,
        });
    }
}

fn collect_open_warning(saved: &State, live: bool, out: &mut Vec<Reason>) {
    let Some(open) = saved.open.as_ref().filter(|_| live) else {
        return;
    };
    let msg = if open.silence_id.is_some() {
        "No response to work health check"
    } else {
        "Work health check awaiting response"
    };
    push_warning(out, msg, unix_to_rfc3339(open.deadline));
}

fn collect_live_warnings(saved: &State, flags: (bool, bool), out: &mut Vec<Reason>) {
    let (active, current) = flags;
    let live = active && current;
    if live && saved.response_without_new_progress {
        let at = saved.observed.and_then(unix_to_rfc3339);
        push_warning(out, "Handler responded without new progress", at);
    }
    if live && saved.wait.is_some() && saved.wait_overdue {
        push_warning(out, "Reported wait exceeded check interval", None);
    }
    if note_withheld(saved, active, current) {
        push_warning(out, "Work health note withheld", None);
    }
}

pub(crate) fn collect_warnings(
    archived_scope: bool,
    running_sources: i64,
    saved: &State,
    facts: &HealthFacts,
    flags: (bool, bool),
    enabled: bool,
) -> Vec<Reason> {
    let (active, current) = flags;
    let mut warnings = Vec::new();
    collect_open_warning(saved, active && current, &mut warnings);
    if active && enabled && facts.target.is_none() {
        push_warning(&mut warnings, "Active ticket has no live handler", None);
    }
    collect_live_warnings(saved, flags, &mut warnings);
    if saved.observed.is_some() && !current && !archived_scope {
        push_warning(
            &mut warnings,
            "Work health state needs reconciliation",
            None,
        );
    }
    if running_sources > 0 {
        push_warning(
            &mut warnings,
            "Source execution is still active or stop-unverified",
            None,
        );
    }
    warnings
}
