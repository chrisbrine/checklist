//! Plain words for an agent whose folder has no usable project binding (CL-1027).
//!
//! The broker knows the folder of a conversation and the server knows its bindings. The
//! agent otherwise sees only late effects: an ambiguous project, no `work_source_capture`.

use checklist_client::commands::{
    FolderState,
    mcp::{listing::attach_to_result, tool_error_details},
};
use serde_json::{Value, json};
use std::{fmt::Display, io};

const LOST: &str = "FOLDER_BINDING_LOST";
const BLOCK: &str = "folder_binding";
/// The answers that an agent reads first carry the block.
const FIRST_ANSWERS: [&str; 4] = [
    "project_resolve",
    "service_info",
    "work_claim",
    "work_submit_prepare",
];
/// A refusal of these tools can be an effect of the missing binding.
const EFFECTS: [&str; 4] = [
    "work_claim",
    "work_submit_prepare",
    "work_submit",
    "work_source_capture",
];
const TAKE_OVER: &str = "Take a ticket that you claimed over with work_takeover there.";

/// Why a conversation could not enroll.
pub struct EnrollRefusal {
    /// The reason for the host's journal.
    pub reason: String,
    /// The conversation's folder binding is gone, so another try cannot help.
    pub folder: Option<FolderNotice>,
    /// The parent session of a subagent can be revoked or stale.
    pub stale_parent: bool,
}

impl EnrollRefusal {
    pub fn other(reason: impl Display) -> Self {
        Self {
            reason: reason.to_string(),
            folder: None,
            stale_parent: false,
        }
    }

    /// The conversation enrolled in its folder before and lost that binding.
    pub fn stopped(folder: Option<FolderNotice>) -> Self {
        Self {
            folder,
            ..Self::other("folder binding lost")
        }
    }
}

impl From<io::Error> for EnrollRefusal {
    fn from(error: io::Error) -> Self {
        Self::other(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderNotice {
    path: String,
    state: FolderState,
}

impl FolderNotice {
    /// Nothing needs saying about a conversation that enrolled with its folder's binding.
    pub fn new(path: &str, state: FolderState) -> Option<Self> {
        (state != FolderState::Bound).then(|| Self {
            path: path.to_owned(),
            state,
        })
    }

    /// The folder was bound from a conversation that keeps its own enrollment.
    pub fn bound_now(&mut self) {
        self.state = FolderState::BoundForNewConversations;
    }

    fn reason(&self) -> String {
        let path = &self.path;
        match self.state {
            FolderState::Bound | FolderState::BoundForNewConversations => {
                format!(
                    "The folder {path} is bound to a project, but this conversation keeps its earlier enrollment."
                )
            }
            FolderState::NotBound => format!("The folder {path} is not bound to a project now."),
            FolderState::NotRecognised => format!(
                "The folder {path} is not bound to a project now. An earlier binding does not fit it any more, because the folder was moved, replaced or restored."
            ),
            FolderState::Ambiguous => format!(
                "The folder {path} is not bound to a project now, because earlier bindings of more than one project fit it."
            ),
            FolderState::ProjectClosed => format!(
                "The folder {path} is bound to a project that is archived or closed to this agent."
            ),
            FolderState::Revoked => {
                format!("The owner ended the binding of the folder {path}.")
            }
            FolderState::ConversationEnded => {
                format!("Checklist ended this conversation in the folder {path}.")
            }
        }
    }

    fn steps(&self) -> &'static [&'static str] {
        match self.state {
            FolderState::NotBound | FolderState::NotRecognised | FolderState::Ambiguous => &[
                "Call project_workspace_bind in this folder with the project's ID (project_list names the projects).",
                "Start a new conversation in this folder and go on there.",
            ],
            FolderState::Bound
            | FolderState::BoundForNewConversations
            | FolderState::ConversationEnded => {
                &["Start a new conversation in this folder and go on there."]
            }
            FolderState::ProjectClosed | FolderState::Revoked => &[
                "Ask the owner. An agent cannot bind this folder again; another folder can be bound.",
            ],
        }
    }

    fn message(&self) -> String {
        let effect = "This conversation has no file reservations and no work_source_capture here.";
        format!("{} {effect} {}", self.reason(), self.steps().join(" "))
    }

    fn block(&self) -> Value {
        json!({"state":self.state,"path":self.path,"message":self.message(),"next_steps":self.steps()})
    }

    /// Add the block to an answer of `tool` that the agent reads first, or to a refusal that
    /// the missing binding can explain.
    pub fn attach(&self, tool: &str, reply: &mut Value) {
        let refused = reply["result"]["isError"] == true;
        if refused && EFFECTS.contains(&tool) {
            self.explain(&mut reply["result"]);
        } else if !refused && FIRST_ANSWERS.contains(&tool) {
            attach_to_result(reply, BLOCK, self.block());
        }
    }

    fn explain(&self, refusal: &mut Value) {
        if let Some(error) = refusal["structuredContent"]["error"].as_object_mut() {
            error.entry("details").or_insert_with(|| json!({}))[BLOCK] = self.block();
        }
        if let Some(Value::String(text)) = refusal.pointer_mut("/content/0/text") {
            text.push(' ');
            text.push_str(&self.message());
        }
    }

    /// The refusal of a conversation that enrolled in the folder before and cannot go on
    /// with that binding. Sending the call again does not help.
    pub fn stopped(&self, id: Value) -> Value {
        let mut steps = self.steps().join(" ");
        if self.steps().len() > 1 {
            steps = "Start a new conversation in this folder, call project_workspace_bind there with the project's ID, and go on in one more new conversation.".into();
        }
        let reason = if self.state == FolderState::BoundForNewConversations {
            format!("The folder {} has a newer binding now.", self.path)
        } else {
            self.reason()
        };
        let message = format!(
            "{LOST}: Checklist did not send this call. {reason} This conversation enrolled with an earlier binding and cannot go on. {steps} {TAKE_OVER}"
        );
        tool_error_details(id, LOST, &message, json!({BLOCK:self.block()}), None)
    }
}

#[cfg(test)]
mod tests;
