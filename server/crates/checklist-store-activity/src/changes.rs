//! Anchor selection types and canonical scope targets for `changes_list` (CL-720).

#[cfg(test)]
mod tests;

use checklist_store_core::Error;
use serde_json::{Value, json};

pub(crate) const RETENTION_MODE: &str = "client_retained_last_received";

/// Explicit starting anchor for a `changes_list` feed read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangesAnchor {
    CurrentSnapshot,
    LatestCheckpoint,
    LastResume,
    BeginningOfHistory,
}

impl ChangesAnchor {
    pub const ALL: [&'static str; 4] = [
        "current_snapshot",
        "latest_checkpoint",
        "last_resume",
        "beginning_of_history",
    ];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "current_snapshot" => Some(Self::CurrentSnapshot),
            "latest_checkpoint" => Some(Self::LatestCheckpoint),
            "last_resume" => Some(Self::LastResume),
            "beginning_of_history" => Some(Self::BeginningOfHistory),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CurrentSnapshot => "current_snapshot",
            Self::LatestCheckpoint => "latest_checkpoint",
            Self::LastResume => "last_resume",
            Self::BeginningOfHistory => "beginning_of_history",
        }
    }
}

/// Read surface that minted a scoped `changes_list` continuation cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ChangesCursorOrigin {
    ChangesList = 1,
    MyWork = 2,
    TaskContext = 3,
    WorkResume = 4,
}

impl ChangesCursorOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChangesList => "changes_list",
            Self::MyWork => "my_work",
            Self::TaskContext => "task_context",
            Self::WorkResume => "work_resume",
        }
    }

    pub(crate) fn from_byte(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::ChangesList),
            2 => Some(Self::MyWork),
            3 => Some(Self::TaskContext),
            4 => Some(Self::WorkResume),
            _ => None,
        }
    }
}

/// Authenticated state stored inside an opaque `changes_list` continuation cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChangesCursorState {
    pub after_seq: i64,
    pub origin: ChangesCursorOrigin,
    pub snapshot_epoch: Option<i64>,
}

/// Event-window snapshot bounds observed inside one read transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotWindow {
    pub floor: i64,
    pub head: i64,
    pub epoch: i64,
    pub now: i64,
}

/// Caller parameters for an anchor-aware `changes_list` query.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChangesReadQuery<'a> {
    pub project: Option<&'a str>,
    pub task: Option<&'a str>,
    pub triage: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub cursor: Option<&'a str>,
    pub start_from: Option<&'a str>,
    pub limit: Option<i64>,
}

/// Validated `changes_list` query parameters ready for scope and anchor resolution.
#[derive(Clone, Copy, Debug)]
pub struct ParsedChangesQuery<'a> {
    pub mode: &'static str,
    pub project: Option<&'a str>,
    pub selector: Option<&'a str>,
    pub cursor: Option<&'a str>,
    pub start_from: Option<ChangesAnchor>,
    pub limit: Option<i64>,
}

/// Typed refusal or store error returned by anchor validation and resolution.
#[derive(Debug)]
pub enum ChangesAnchorError {
    Store(Error),
    Rule(&'static str, Value),
}

impl From<Error> for ChangesAnchorError {
    fn from(err: Error) -> Self {
        Self::Store(err)
    }
}

impl From<sqlx::Error> for ChangesAnchorError {
    fn from(err: sqlx::Error) -> Self {
        Self::Store(err.into())
    }
}

/// Canonical scope target shared between `changes_list` and snapshot continuation minters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangesScopeTarget<'a> {
    Task {
        project_id: &'a str,
        task_id: &'a str,
    },
    Triage {
        project_id: &'a str,
        triage_id: &'a str,
    },
    MyWork {
        project_id: Option<&'a str>,
        session_id: &'a str,
    },
}

impl ChangesScopeTarget<'_> {
    pub fn mode(self) -> &'static str {
        match self {
            Self::Task { .. } => "task",
            Self::Triage { .. } => "triage",
            Self::MyWork { .. } => "my_work",
        }
    }

    fn project_binding(self) -> Value {
        match self {
            Self::Task { project_id, .. } | Self::Triage { project_id, .. } => json!(project_id),
            Self::MyWork { project_id, .. } => json!(project_id),
        }
    }

    fn subject_binding(self) -> Value {
        match self {
            Self::Task { task_id, .. } => json!(task_id),
            Self::Triage { triage_id, .. } => json!(triage_id),
            Self::MyWork { session_id, .. } => json!(session_id),
        }
    }

    /// Cursor query binding shared by `changes_list` and `my_work` / `task_context` / `work_resume`.
    pub fn cursor_binding(self, window_epoch: i64, window_floor: i64) -> Value {
        json!([
            self.mode(),
            self.project_binding(),
            self.subject_binding(),
            window_epoch,
            window_floor
        ])
    }

    /// Scope-only `changes_list` arguments without a cursor or anchor override.
    pub fn changes_list_args(self) -> Value {
        match self {
            Self::Task {
                project_id,
                task_id,
            } => json!({"project_id": project_id, "task_id": task_id}),
            Self::Triage {
                project_id,
                triage_id,
            } => json!({"project_id": project_id, "triage_id": triage_id}),
            Self::MyWork {
                project_id: Some(project_id),
                ..
            } => json!({"scope": "my_work", "project_id": project_id}),
            Self::MyWork {
                project_id: None, ..
            } => json!({"scope": "my_work"}),
        }
    }

    pub(crate) fn scope_descriptor(self) -> Value {
        match self {
            Self::Task {
                project_id,
                task_id,
            } => json!({"mode": "task", "project_id": project_id, "task_id": task_id}),
            Self::Triage {
                project_id,
                triage_id,
            } => json!({"mode": "triage", "project_id": project_id, "triage_id": triage_id}),
            Self::MyWork { project_id, .. } => {
                json!({"mode": "my_work", "project_id": project_id})
            }
        }
    }
}

/// Resolved anchor facts emitted in `changes_list` replies without exposing internal sequences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedAnchorInfo {
    pub requested: Option<ChangesAnchor>,
    pub resolved: &'static str,
    pub default_applied: bool,
    pub snapshot_at: String,
    pub cursor_origin: Option<ChangesCursorOrigin>,
    pub checkpoint_id: Option<String>,
    pub checkpoint_at: Option<String>,
    pub attempt_id: Option<String>,
    pub pre_creation_project_history_excluded: bool,
}
