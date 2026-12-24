use checklist_domain::activity::Settings;
use checklist_store_core::Error;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;

/// Whether the check sends the notes that are due, or only records that one is due.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HealthNotes {
    #[default]
    Withheld,
    Sent,
}

/// Result of a non-blocking background work-health observation for one ticket.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HealthObservation {
    Observed(bool),
    AdmissionLocked,
    ProjectLocked,
    TicketLocked,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthAnswer {
    pub expected_revision: i64,
    pub request_id: String,
    pub progress: Option<String>,
    pub known_wait: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HealthTarget {
    pub kind: String,
    pub id: String,
    pub phase: String,
    pub session_id: String,
    pub generation: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Progress {
    pub at: i64,
    pub clock: String,
    /// Identity of the last substantive checkpoint/submission.
    pub token: String,
}

pub struct HealthFacts {
    pub active_attention: bool,
    pub target: Option<HealthTarget>,
    pub progress: Option<Progress>,
    pub session_state: Option<String>,
    pub last_seen: Option<String>,
    pub known_waits: Vec<Value>,
    pub running_jobs: Vec<Value>,
}

pub trait HealthLookup: Send + Sync {
    /// Select the exact holder or active Triage orchestrator, accepted child
    /// progress and linked waits in this transaction. Check current policy
    /// and attempt/ancestry authorization when choosing a response target.
    fn facts(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
    ) -> impl Future<Output = Result<HealthFacts, Error>> + Send;
}

pub fn validate_settings(value: &Value) -> Result<Settings, Error> {
    let body = value
        .as_object()
        .filter(|body| body.len() == 3)
        .ok_or(Error::InvalidInput)?;
    let minutes = |key: &str| -> Result<u16, Error> {
        let number = body
            .get(key)
            .and_then(Value::as_f64)
            .filter(|n| n.fract() == 0.0 && (1.0..=10_080.0).contains(n))
            .ok_or(Error::InvalidInput)?;
        Ok(number as u16)
    };
    Ok(Settings {
        enabled: body
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or(Error::InvalidInput)?,
        inactivity_minutes: minutes("inactivity_minutes")?,
        response_grace_minutes: minutes("response_grace_minutes")?,
    })
}
