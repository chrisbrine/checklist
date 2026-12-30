use super::{BUDGET, CREATE, PROTOCOL, Protected};
use crate::desktop_providers::Target;
use checklist_client::commands::{Error, Machine};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::timeout;
use uuid::Uuid;

impl Protected {
    pub(crate) async fn report(
        &mut self,
        machine: &Machine,
        target: &Target,
        expected: Expected,
    ) -> Result<Option<Value>, Error> {
        if !self.is_current() {
            return Ok(None);
        }
        let envelope: Envelope = match timeout(BUDGET, self.read()).await {
            Ok(Ok(envelope)) => envelope,
            _ => return Ok(None),
        };
        if !self.is_current()
            || envelope.protocol != PROTOCOL
            || envelope.scope != self.scope
            || envelope.project_id != target.project_id
        {
            return Ok(None);
        }
        let Some(observation) = expected.observation(envelope.event, target) else {
            return Ok(None);
        };
        machine
            .observations(json!({"target":target.wire(),"observation":observation}))
            .await
            .map(Some)
    }
}

/// Correlation references retained by the trusted supervisor from the
/// authorized invocation or the signed owner preparation, before reading the
/// independent provider event.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Expected {
    Start {
        task_id: String,
        attempt_id: Uuid,
        request_id: Uuid,
    },
    OwnerSend {
        task_id: String,
        preparation_id: Uuid,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    protocol: String,
    scope: Value,
    project_id: String,
    event: Event,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Event {
    CreateReply {
        tool: String,
        task_id: String,
        attempt_id: Uuid,
        request_id: Uuid,
        outcome: StartOutcome,
    },
    OwnerSend {
        task_id: String,
        preparation_id: Uuid,
        thread_id: Uuid,
    },
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum StartOutcome {
    Created { thread_id: Uuid },
    Unavailable {},
    Refused {},
    Failed {},
}

impl Expected {
    fn observation(self, event: Event, target: &Target) -> Option<Value> {
        match (self, event) {
            (
                Self::Start {
                    task_id,
                    attempt_id,
                    request_id,
                },
                Event::CreateReply {
                    tool,
                    task_id: echoed_task,
                    attempt_id: echoed_attempt,
                    request_id: echoed_request,
                    outcome,
                },
            ) if tool == CREATE
                && task_id == echoed_task
                && !attempt_id.is_nil()
                && attempt_id == echoed_attempt
                && !request_id.is_nil()
                && request_id == echoed_request =>
            {
                let outcome = start_outcome_json(outcome, target.conversation)?;
                Some(
                    json!({"kind":"codex_handoff_start","task_id":task_id,"attempt_id":attempt_id,"outcome":outcome}),
                )
            }
            (
                Self::OwnerSend {
                    task_id,
                    preparation_id,
                },
                Event::OwnerSend {
                    task_id: echoed_task,
                    preparation_id: echoed_preparation,
                    thread_id,
                },
            ) if task_id == echoed_task
                && !preparation_id.is_nil()
                && preparation_id == echoed_preparation
                && thread_id == target.conversation =>
            {
                Some(
                    json!({"kind":"codex_handoff_owner_send","task_id":task_id,"preparation_id":preparation_id}),
                )
            }
            _ => None,
        }
    }
}

fn start_outcome_json(outcome: StartOutcome, conversation: Uuid) -> Option<Value> {
    match outcome {
        StartOutcome::Created { thread_id } if !thread_id.is_nil() && thread_id != conversation => {
            Some(json!({"state":"created","thread_id":thread_id}))
        }
        StartOutcome::Created { .. } => None,
        StartOutcome::Unavailable {} => Some(json!({"state":"unavailable"})),
        StartOutcome::Refused {} => Some(json!({"state":"refused"})),
        StartOutcome::Failed {} => Some(json!({"state":"failed"})),
    }
}
