//! Why a receipt cannot be sent and what the caller does next (CL-610, CL-622).
//!
//! Every `RECEIPT_UNAVAILABLE` carries `details {reason, retryable, next_step}`.
//! `retryable` is true only for a temporary cause: a busy output budget, a
//! request timeout, store contention or a lost store connection. `next_step`
//! names the read that fits the receipt's kind.

use axum::http::StatusCode;
use serde_json::{Value, json};

/// Why a committed command's receipt cannot be projected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceiptFault {
    /// The settled result is larger than one reply after bounding.
    TooLarge,
    /// The output budget or request deadline could not hold the reply now.
    Busy,
    /// The reply could not be encoded, and a retry encodes it the same way.
    ProjectionFailed,
    /// The store could not read the receipt now (contention or connection).
    ReadFailed,
    /// The store refused the read for a cause that a retry does not clear.
    StoreRefused,
    /// The caller no longer holds the access that admitted the command.
    AuthorityChanged,
    /// The receipt is no longer readable as recorded.
    Unreadable,
}

impl ReceiptFault {
    /// Classify a failed output projection by its transport status.
    ///
    /// Only 429 (output budget busy), 408 (projection deadline), 503 and 504
    /// are temporary. A 400, 415 or 500 projection failure repeats on retry.
    pub fn from_status(status: StatusCode) -> Self {
        match status {
            StatusCode::PAYLOAD_TOO_LARGE => Self::TooLarge,
            StatusCode::TOO_MANY_REQUESTS
            | StatusCode::REQUEST_TIMEOUT
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT => Self::Busy,
            _ => Self::ProjectionFailed,
        }
    }

    /// Classify a failed receipt read by the store cause's code and SQLSTATE.
    pub fn from_cause(code: &str, sqlstate: Option<&str>) -> Self {
        match code {
            "FORBIDDEN" | "OWNER_PROOF_REFUSED" | "CAPABILITY_FORBIDDEN" | "UNAUTHENTICATED" => {
                Self::AuthorityChanged
            }
            "LEASE_LOST" | "OBJECT_WORK_BUSY" | "OBJECT_TRANSFER_IN_FLIGHT" => Self::ReadFailed,
            "STORE_UNAVAILABLE" if sqlstate.is_none_or(temporary_sqlstate) => Self::ReadFailed,
            "STORE_UNAVAILABLE" | "STORE_FENCED" | "STORE_CONTINUITY_UNPROVED" => {
                Self::StoreRefused
            }
            _ => Self::Unreadable,
        }
    }

    /// Whether repeating the same read can succeed without other action.
    pub fn retryable(self) -> bool {
        matches!(self, Self::Busy | Self::ReadFailed)
    }

    fn reason(self) -> &'static str {
        match self {
            Self::TooLarge => "result_too_large",
            Self::Busy => "output_busy",
            Self::ProjectionFailed => "projection_failed",
            Self::ReadFailed => "receipt_read_failed",
            Self::StoreRefused => "store_refused",
            Self::AuthorityChanged => "authority_changed",
            Self::Unreadable => "receipt_unreadable",
        }
    }

    fn next_step(self, kind: ReceiptKind) -> String {
        let read = kind.read();
        match self {
            Self::Busy | Self::ReadFailed => format!(
                "The command's outcome is unchanged. Retry this read, or resend the identical request with this command_id, after a short wait; it never runs the command twice. If it keeps failing, read {read}."
            ),
            Self::TooLarge => format!(
                "The command committed, but its receipt is larger than one reply. Do not resend it. Read {read}."
            ),
            Self::ProjectionFailed => format!(
                "The command's outcome is unchanged, but this reply cannot be encoded and a retry fails the same way. Do not resend it. Read {read}."
            ),
            Self::StoreRefused => format!(
                "The store refused the receipt read, and a retry does not help until the service recovers. Do not resend the command. Read {read} when the service is available."
            ),
            Self::AuthorityChanged => format!(
                "This caller no longer holds the access that admitted the command. Read {read} with current access."
            ),
            Self::Unreadable => format!(
                "The receipt is no longer readable as recorded. Do not resend the command. Read {read}."
            ),
        }
    }
}

/// The kind of record a receipt changed, which selects the read to advise.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceiptKind {
    /// A batch command with a per-member result.
    Batch,
    /// A ticket command, including bulk edits.
    Ticket,
    /// A project, epic, status, tag, policy or Triage command.
    Project,
    /// A media round, type, intake or decision command.
    Media,
    /// An attachment, upload, storage settlement or project icon command.
    Attachment,
    /// A project or owner settings command.
    Settings,
    /// A session, enrollment or agent identity command.
    Identity,
    /// Any other command, or a read whose command is not known.
    Command,
}

impl ReceiptKind {
    /// The kind of a command by its method name.
    pub fn of_method(method: &str) -> Self {
        let family = method.split('_').next().unwrap_or_default();
        match (method, family) {
            ("storage_missing_settle" | "project_icon_import", _) | (_, "attachment") => {
                Self::Attachment
            }
            ("project_settings_save" | "archive_storage_settings", _) | (_, "backup") => {
                Self::Settings
            }
            (_, "batch") => Self::Batch,
            (_, "media") => Self::Media,
            (_, "task" | "work" | "review" | "finding" | "direction") => Self::Ticket,
            ("human_request_create" | "human_request_revise" | "human_request_cancel", _) => {
                Self::Ticket
            }
            (_, "project" | "epic" | "status" | "tag" | "group" | "policy" | "triage") => {
                Self::Project
            }
            (_, "session" | "agent" | "codex" | "orchestrator") => Self::Identity,
            _ => Self::Command,
        }
    }

    /// The kind of a settled receipt by its shape, when its method is unknown.
    pub fn of_receipt(value: &Value) -> Self {
        if super::is_batch_receipt(value) {
            Self::Batch
        } else if super::is_bulk_receipt(value) {
            Self::Ticket
        } else {
            Self::Command
        }
    }

    fn read(self) -> &'static str {
        match self {
            Self::Batch => {
                "batch_get with the batch_id, or task_context with detail_level full for each member ticket"
            }
            Self::Ticket => "task_context with detail_level full for the ticket",
            Self::Project => "project_list, taxonomy_get, policy_get, epic_list or triage_list",
            Self::Media => {
                "media_round_get, media_type_get, media_intake_get or media_decision_list for the changed record"
            }
            Self::Attachment => {
                "attachment_list for the ticket, or project_list for a project icon"
            }
            Self::Settings => {
                "project_settings_get, archive_storage_settings or backup_retention_status"
            }
            Self::Identity => "session_list for the changed session",
            Self::Command => {
                "the changed record's own read, such as task_context with detail_level full for a ticket"
            }
        }
    }
}

/// The `details` object of a `RECEIPT_UNAVAILABLE` refusal.
pub fn receipt_details(fault: ReceiptFault, kind: ReceiptKind) -> Value {
    json!({"reason":fault.reason(),"retryable":fault.retryable(),"next_step":fault.next_step(kind)})
}

/// Add the explanation to existing refusal details, keeping their other fields.
pub fn explain_details(details: &mut Value, fault: ReceiptFault, kind: ReceiptKind) {
    let Value::Object(explained) = receipt_details(fault, kind) else {
        return;
    };
    if let Value::Object(fields) = details {
        fields.extend(explained);
    } else {
        *details = Value::Object(explained);
    }
}

/// The bounded `RECEIPT_UNAVAILABLE` refusal with its reason.
pub fn explained_receipt(command_id: &str, fault: ReceiptFault, kind: ReceiptKind) -> Value {
    receipt_refusal(command_id, receipt_details(fault, kind))
}

/// The bounded `RECEIPT_UNAVAILABLE` refusal with already explained details.
pub fn receipt_refusal(command_id: &str, details: Value) -> Value {
    json!({"command_id":command_id,"error":{"code":"RECEIPT_UNAVAILABLE","details":details}})
}

fn temporary_sqlstate(state: &str) -> bool {
    // 08 connection, 40 rollback (serialization or deadlock), 53 resources,
    // 57 operator intervention (statement timeout, shutdown), 55P03 lock wait.
    matches!(state.get(..2), Some("08" | "40" | "53" | "57")) || state == "55P03"
}
