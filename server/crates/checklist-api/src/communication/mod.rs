//! Package 3E registration fragment. 3I owns the shared registry and HTTP
//! response envelope. Admitted writes bind provenance before calling storage.

use crate::identity::StrictJson;
use checklist_domain::identity::Permission;
use checklist_store::{
    Error,
    admission::{Receipt, RemovalScope},
    communication::{self as store, Author},
    identity::{AgentAction, AuthError, IdentityService, Mutation, OwnerCommand},
};
use serde_json::{Value, value::RawValue};
use std::collections::BTreeMap;

pub const PROJECT_INBOX: &str = "/v1/projects/{project_id}/inbox";
pub const ALL_PROJECTS_INBOX: &str = "/v1/queries/session_inbox";
pub const DELIVERIES: &str = "/v1/projects/{project_id}/messages/{message_id}/deliveries";
pub const REQUEST: &str = "/v1/projects/{project_id}/requests/{request_id}";
pub const AGENTS_RECEIVED: &str = "/v1/agents/{session_id}/received";
pub const RECEIVED_BODY_CONTENT_TYPE: &str = "text/plain; charset=utf-8";
pub const RECEIVED_BODY_CACHE_CONTROL: &str = "no-store";

pub const WORKER_COMMANDS: &[&str] = &[
    "message_mentions_prepare",
    "message_send",
    "message_ack",
    "human_request_create",
    "human_request_revise",
    "human_request_snooze",
    "human_request_cancel",
    "direction_waive",
    "orchestrator_designation_apply_answer",
];
pub const OWNER_COMMANDS: &[&str] = &[
    "message_mentions_prepare",
    "message_send",
    "human_request_revise",
    "human_request_snooze",
    "human_request_cancel",
    "human_request_answer",
    "direction_waive",
    "checklist_orchestrator_set",
];

pub fn worker_read_action(method: &str) -> Option<AgentAction> {
    let method = ["message_delivery_list", "session_inbox"]
        .into_iter()
        .find(|name| *name == method)?;
    Some(AgentAction {
        method,
        capability: method,
        role: "worker",
        permission: Permission::Read,
    })
}

fn check_command_args(method: &str, args: &Value) -> Result<(), Error> {
    if !args.is_object() {
        return Err(Error::InvalidInput);
    }
    // This check deliberately precedes receipt replay for legacy malformed
    // intents. Its error is never proof that an earlier write did not commit.
    if method == "message_send"
        && let Some(value) = args.get("recipient")
    {
        let checklist_domain::communication::Recipient::Session { session_id } =
            serde_json::from_value(value.clone()).map_err(|_| Error::InvalidInput)?;
        if !checklist_domain::identity::identifier_valid(&session_id) {
            return Err(Error::InvalidInput);
        }
    }
    Ok(())
}

pub struct CommandArgs<'a> {
    method: &'a str,
    normalized: Value,
}

impl CommandArgs<'_> {
    /// For command signing. A rich note binds its canonical companion as JSON text.
    pub fn normalized(&self) -> &Value {
        &self.normalized
    }
}

/// Decode command arguments from the original bytes, rejecting duplicate keys.
pub fn decode_command_args<'a>(method: &'a str, body: &[u8]) -> Result<CommandArgs<'a>, Error> {
    const STANDARD_LIMIT: usize = 256 * 1024;
    const RICH_NOTE_LIMIT: usize = 512 * 1024;
    let limit = if method == "message_send" {
        RICH_NOTE_LIMIT
    } else {
        STANDARD_LIMIT
    };
    if body.len() > limit {
        return Err(Error::InvalidInput);
    }
    let StrictJson(mut args) = serde_json::from_slice(body).map_err(|_| Error::InvalidInput)?;
    if body.len() > STANDARD_LIMIT && args.get("content").is_none() {
        return Err(Error::InvalidInput);
    }
    check_command_args(method, &args)?;
    if method == "message_send" && args.get("content").is_some() {
        // StrictJson checked all keys for duplicates. Take the companion from the
        // same bytes before its numbers are converted to serde_json::Number.
        let fields: BTreeMap<String, &RawValue> =
            serde_json::from_slice(body).map_err(|_| Error::InvalidInput)?;
        args["content"] = Value::String(store::canonical_content(fields["content"])?);
    }
    Ok(CommandArgs {
        method,
        normalized: args,
    })
}

/// Submit arguments prepared by `decode_command_args`.
pub async fn worker_write<'a>(
    identity: &'a IdentityService,
    access: &'a str,
    project: &'a str,
    args: &'a CommandArgs<'a>,
    mutation: Mutation<'a>,
) -> Result<Receipt, AuthError> {
    worker_write_composed(identity, access, project, args, mutation, None).await
}

pub(crate) async fn worker_write_composed<'a>(
    identity: &'a IdentityService,
    access: &'a str,
    project: &'a str,
    args: &'a CommandArgs<'a>,
    mutation: Mutation<'a>,
    review_store: Option<std::sync::Arc<checklist_store::Store>>,
) -> Result<Receipt, AuthError> {
    let method = args.method;
    let args = args.normalized();
    check_command_args(method, args)?;
    let method = WORKER_COMMANDS
        .iter()
        .copied()
        .find(|name| *name == method)
        .ok_or(Error::Unauthorized)?;
    if mutation.signature.is_some() {
        return Err(Error::InvalidInput.into());
    }
    let action = AgentAction {
        method,
        capability: method,
        role: "worker",
        permission: Permission::Write,
    };
    identity
        .submit_worker_communication(
            access,
            checklist_store::identity::AgentCommand {
                project,
                action,
                mutation,
                args,
            },
            review_store,
        )
        .await
}

/// Submit arguments prepared by `decode_command_args` and signed in that form.
pub async fn owner_write(
    identity: &IdentityService,
    access: &str,
    project: Option<&str>,
    args: &CommandArgs<'_>,
    mutation: Mutation<'_>,
) -> Result<Receipt, AuthError> {
    owner_write_composed(identity, access, project, args, mutation, None).await
}

#[derive(Clone)]
pub(crate) struct OwnerReview {
    pub(crate) store: std::sync::Arc<checklist_store::Store>,
    pub(crate) inspection: Option<checklist_store::identity::ApprovalAttachment>,
}

pub(crate) async fn owner_write_composed(
    identity: &IdentityService,
    access: &str,
    project: Option<&str>,
    args: &CommandArgs<'_>,
    mutation: Mutation<'_>,
    review_store: Option<OwnerReview>,
) -> Result<Receipt, AuthError> {
    let method = args.method;
    let args = args.normalized();
    check_command_args(method, args)?;
    if !OWNER_COMMANDS.contains(&method)
        || (method == "checklist_orchestrator_set") != project.is_none()
    {
        return Err(Error::Unauthorized.into());
    }
    let command = OwnerCommand {
        method,
        project,
        command_id: mutation.command_id,
        admission: mutation.admission,
        signature: mutation.signature,
        args,
        legacy_digest: None,
        removal_scope: if project.is_some() {
            RemovalScope::Project
        } else {
            RemovalScope::Store
        },
        removes_content: false,
    };
    if let (Some(_), Some(review)) = (project, review_store) {
        return identity
            .submit_owner_communication(access, command, review.store, review.inspection)
            .await;
    }
    let method = method.to_owned();
    let project = project.map(str::to_owned);
    let args = args.clone();
    identity
        .submit_owner(access, command, {
            let method = method.clone();
            let project = project.clone();
            let args = args.clone();
            move |db, owner| {
                let method = method.clone();
                let project = project.clone();
                let args = args.clone();
                Box::pin(async move {
                    match project {
                        Some(project) => {
                            store::apply(db, &method, &project, &args, Author::Owner(&owner)).await
                        }
                        None => store::set_owner(db, &args, &owner).await,
                    }
                })
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn communication_requires_the_closed_recipient_shape() {
        let ok = br#"{"body":"fixture","recipient":{"kind":"session","session_id":"worker"}}"#;
        assert!(decode_command_args("message_send", ok).is_ok());
        for bad in [
            br#"{"recipient":{"kind":"session","session_id":"worker","session_id":"other"}}"#
                .as_slice(),
            br#"{"recipient":{"kind":"session","session_id":"worker","generation":"1"}}"#,
            br#"{"recipient":null}"#,
            br#"{"recipient":{"session_id":"worker"}}"#,
        ] {
            assert!(decode_command_args("message_send", bad).is_err());
        }
    }

    #[test]
    fn communication_signs_exact_rich_numbers_and_rejects_duplicate_keys() {
        let decode = |body: &str| decode_command_args("message_send", body.as_bytes());
        let original =
            decode(r#"{"body":"test","content":{"x":18446744073709551616,"y":1}}"#).unwrap();
        let reordered =
            decode(r#"{"content":{"y":1, "x":18446744073709551616},"body":"test"}"#).unwrap();
        let different =
            decode(r#"{"body":"test","content":{"x":18446744073709551617,"y":1}}"#).unwrap();
        assert_eq!(original.normalized(), reordered.normalized());
        assert_ne!(original.normalized(), different.normalized());
        assert!(decode(r#"{"body":"test","content":{"x":1,"\u0078":2}}"#).is_err());
    }

    #[test]
    fn communication_allows_rich_note_wire_overhead() {
        // Six wire bytes for each character in the plain body and its v1 fallback.
        // The rich size charge is the plain body's UTF-8 length plus the encoded object.
        let text = r"\u0007".repeat(32_000);
        let note = format!(
            r#"{{"task_id":"ticket","body":"{text}","content":{{"schema_version":1,"blocks":[{{"block_id":"summary","type":"markdown","fallback":"{text}"}}]}}}}"#,
        );
        assert!(decode_command_args("message_send", note.as_bytes()).is_ok());
        let plain = format!(r#"{{"body":"{text}{text}"}}"#);
        assert!(decode_command_args("message_send", plain.as_bytes()).is_err());
        assert!(decode_command_args("message_ack", note.as_bytes()).is_err());
    }
}
