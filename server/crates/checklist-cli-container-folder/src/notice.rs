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
/// A refusal of these tools can be an effect of the missing binding, see `explains`.
const EFFECTS: [&str; 4] = [
    "work_claim",
    "work_submit_prepare",
    "work_submit",
    "work_source_capture",
];
const CAPTURE_FIELD: &str = "evidence_manifest.source_capture";
const NEW_CONVERSATION: &str = "Start a new conversation in this folder and go on there.";
/// The way out of a folder that keeps its project or its revocation, tried by the reviewer of
/// CL-1027. A folder is recognised by its inode and birth time, so a new one starts free.
macro_rules! new_folder {
    ($when:literal) => {
        concat!(
            $when,
            " a new folder: rename this one, make a new top-level folder at the old path, move the contents into it, start a conversation there and call project_workspace_bind."
        )
    };
}
pub(crate) use new_folder;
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
            FolderState::BindingEnded => format!(
                "The folder {path} is not bound to a project now. Its earlier binding ended, because the agent service was connected again or lost the project, or because a backup was restored."
            ),
            FolderState::ProjectClosed => format!(
                "The folder {path} is bound to a project that is archived or closed to this agent."
            ),
            FolderState::Revoked => {
                format!("The binding of the folder {path} was revoked.")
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
                NEW_CONVERSATION,
            ],
            FolderState::BindingEnded => &[
                "Call project_workspace_bind in this folder with the ID of the same project. Another project is refused.",
                NEW_CONVERSATION,
            ],
            FolderState::Bound
            | FolderState::BoundForNewConversations
            | FolderState::ConversationEnded => &[NEW_CONVERSATION],
            FolderState::ProjectClosed => &[
                "Ask the owner to open the project for this agent. The folder stays with it.",
                new_folder!("For another project, use"),
            ],
            FolderState::Revoked => &[
                "Ask the owner. This folder cannot be bound again.",
                new_folder!("If the owner agrees, use"),
            ],
        }
    }

    /// An agent can bind the folder where it is.
    fn bindable(&self) -> bool {
        matches!(
            self.state,
            FolderState::NotBound
                | FolderState::NotRecognised
                | FolderState::Ambiguous
                | FolderState::BindingEnded
        )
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
        if refused && EFFECTS.contains(&tool) && explains(&reply["result"]) {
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
        let steps = if self.bindable() {
            "Start a new conversation in this folder, call project_workspace_bind there with the project's ID, and go on in one more new conversation.".into()
        } else {
            self.steps().join(" ")
        };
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

/// The refusal says that this conversation cannot reserve or capture files here, or that the
/// hand-in has no capture. A stale revision or a foreign claim has nothing to do with it.
fn explains(refusal: &Value) -> bool {
    let error = &refusal["structuredContent"]["error"];
    let field = error["details"]["field"].as_str();
    match error["code"].as_str() {
        Some("FILE_ACCESS_REQUIRED" | "SOURCE_ATTESTATION_REFUSED") => true,
        Some("INVALID_INPUT") => field.is_some_and(|field| field.starts_with(CAPTURE_FIELD)),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
