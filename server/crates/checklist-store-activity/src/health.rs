use checklist_store_core::Error;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;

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
