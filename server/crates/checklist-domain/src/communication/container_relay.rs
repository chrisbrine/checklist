pub use checklist_wire::wake_context::{
    CONTAINER_HINT_SSE_LIMIT, WAKE_CONTEXT_HEADER, WAKE_CONTEXT_VERSION, WakeContext,
    WakeContextRaw,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const ROUTE: &str = "t3_thread_send";

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Outcome {
    Relayed,
    Refused { reason: Reason },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Disabled,
    CodexUnsupported,
    MissingWakeMetadata,
    StaleGeneration,
    BeforeActivation,
    NoteAge,
    NoHostRoute,
    InvalidThreadId,
    ProviderChanged,
    T3ThreadMismatch,
    T3ThreadUnavailable,
    Cooldown,
    Outstanding,
    AlreadyPickedUp,
    StateUnavailable,
    DockerNotStarted,
    T3Command,
    T3Timeout,
}

impl Outcome {
    pub fn receipt(self) -> Value {
        match self {
            Self::Relayed => json!({"route":ROUTE,"result":"relayed"}),
            Self::Refused { reason } => json!({"route":ROUTE,"result":"refused","reason":reason}),
        }
    }
}
