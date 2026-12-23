//! The state that a work health check saves in its ticket.

use super::health::{HealthTarget, Progress};
use checklist_domain::activity::Settings;
use serde::{Deserialize, Serialize};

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
