//! The state that a work health check saves in its ticket, plus pure state helpers.

use super::health::{HealthFacts, HealthTarget, Progress, validate_settings};
use checklist_domain::activity::{Advisory, Check, Settings};
use checklist_store_core::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(sqlx::FromRow)]
pub struct Ticket {
    pub revision: i64,
    category: String,
    pub acceptance: i64,
    pub manifest: Option<String>,
    created: Option<i64>,
    health: Option<Value>,
    settings: Option<Value>,
    pub settings_generation: Option<String>,
    settings_changed_at: Option<i64>,
}

impl Ticket {
    pub fn settings(&self) -> Result<Settings, Error> {
        self.settings
            .as_ref()
            .map(validate_settings)
            .transpose()
            .map(|settings| settings.unwrap_or_default())
            .map_err(|_| Error::Conflict)
    }

    pub fn eligible(&self, facts: &HealthFacts) -> bool {
        facts.active_attention
            && (!matches!(self.category.as_str(), "queued" | "parked" | "blocked")
                || facts
                    .target
                    .as_ref()
                    .is_some_and(|target| target.kind == "attempt"))
    }

    pub fn inactive_outcome(&self) -> &'static str {
        match self.category.as_str() {
            "queued" => "ticket_queued",
            "parked" => "ticket_parked",
            "blocked" => "ticket_blocked",
            _ => "ticket_inactive",
        }
    }

    /// Saved service state; records without `baseline` are retired Mac records and count as none.
    pub fn state(&self) -> Result<State, Error> {
        self.health
            .clone()
            .filter(|saved| saved.get("baseline").is_some())
            .map(serde_json::from_value)
            .transpose()
            .map(|state| state.unwrap_or_default())
            .map_err(|_| Error::Conflict)
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct State {
    pub target: Option<HealthTarget>,
    #[serde(default)]
    pub settings: Settings,
    pub settings_generation: Option<String>,
    pub acceptance: Option<i64>,
    pub manifest: Option<String>,
    pub observed: Option<i64>,
    pub baseline: i64,
    pub progress: Option<Progress>,
    pub open: Option<Open>,
    pub wait: Option<Wait>,
    #[serde(default)]
    pub wait_overdue: bool,
    pub response_without_new_progress: bool,
    /// A request or no-response note is due and was not sent.
    #[serde(default)]
    pub withheld: bool,
}

impl State {
    /// What ticket pages and the Overview show of a state.
    pub fn shown(&self) -> [bool; 5] {
        [
            self.open.is_some(),
            self.open
                .as_ref()
                .is_some_and(|open| open.silence_id.is_some()),
            self.wait.is_some(),
            self.wait_overdue,
            self.response_without_new_progress,
        ]
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Open {
    pub id: String,
    pub deadline: i64,
    pub silence_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Wait {
    pub reason: String,
    pub since: i64,
    pub request_id: String,
}

pub fn baseline(ticket: &Ticket, facts: &HealthFacts, old: Option<i64>, now: i64) -> i64 {
    old.unwrap_or_else(|| {
        facts
            .progress
            .as_ref()
            .map(|p| p.at)
            .or(ticket.created)
            .unwrap_or(now)
    })
    .max(facts.progress.as_ref().map_or(i64::MIN, |p| p.at))
    .max(ticket.settings_changed_at.unwrap_or(i64::MIN))
    .min(now)
}

pub fn check(state: &State, ticket: &Ticket, facts: &HealthFacts, at: i64) -> Check {
    if let Some(open) = &state.open {
        Check::Requested {
            deadline: open.deadline,
            silence_recorded: open.silence_id.is_some(),
        }
    } else if let Some(wait) = &state.wait {
        Check::ReportedWait {
            since: wait.since.max(state.baseline),
        }
    } else {
        Check::Idle {
            since: baseline(ticket, facts, Some(state.baseline), at),
        }
    }
}

pub fn note_is_due(state: &State, advisory: Advisory) -> bool {
    let open = state.open.as_ref();
    match advisory {
        Advisory::Request => true,
        Advisory::NoResponse => open.is_some_and(|open| open.silence_id.is_none()),
        _ => false,
    }
}

pub fn note_withheld(saved: &State, active: bool, current: bool) -> bool {
    active && current && saved.withheld
}

pub fn state_name(
    saved: &State,
    facts: &HealthFacts,
    settings: Settings,
    active: bool,
    current: bool,
) -> &'static str {
    let pending = saved.open.as_ref().filter(|_| current);
    if !active {
        "inactive"
    } else if !settings.enabled {
        "paused"
    } else if let Some(pending) = pending {
        if pending.silence_id.is_some() {
            "no_response"
        } else {
            "awaiting_response"
        }
    } else if facts.target.is_none() {
        "missing_handler"
    } else if saved.observed.is_none() {
        "pending_check"
    } else {
        "current"
    }
}

pub fn target_value(facts: &HealthFacts) -> Value {
    facts
        .target
        .as_ref()
        .map(|target| {
            json!({
                "kind":target.kind,"id":target.id,"phase":target.phase,"session_id":target.session_id,
                "generation":target.generation.to_string()
            })
        })
        .unwrap_or_else(|| {
            json!({
                "kind":"missing_handler","id":"missing","phase":"unknown","session_id":"","generation":""
            })
        })
}

pub fn next_check(
    saved: &State,
    ticket: &Ticket,
    facts: &HealthFacts,
    settings: Settings,
    current: bool,
    current_time: i64,
) -> Option<i64> {
    let pending = saved.open.as_ref().filter(|_| current);
    let wait = saved.wait.as_ref().filter(|_| current);
    let active = ticket.eligible(facts);
    let interval = i64::from(settings.inactivity_minutes) * 60;
    let waiting = pending.is_none_or(|item| item.silence_id.is_none());
    if active && settings.enabled && waiting && !(current && saved.withheld) {
        let due = pending.map(|item| item.deadline).unwrap_or_else(|| {
            let observed = saved.observed.filter(|_| current).map(|_| saved.baseline);
            baseline(ticket, facts, observed, current_time)
                .max(wait.map_or(i64::MIN, |w| w.since))
                .saturating_add(interval)
        });
        if wait.is_some() && saved.wait_overdue && due <= current_time {
            return None;
        }
        Some(due)
    } else {
        None
    }
}
