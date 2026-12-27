//! Shared Tickets, Epics and Triages read contract records (CL-864 T0 / CL-913).
use super::*;

record!(DefaultView; group_by: String, order_by: String);
record!(TriageOrchestration; state: String, connection: Option<String>, progress: Option<String>, started_at: Option<String>);
record!(ReviewRequirements; checks: Vec<String>, reject_bar: Option<String>, required_evidence: Vec<String>, policy_revision: Option<String>);
record!(StatusCount; category: String, name: String, count: String);
record!(Step;
    as_of: String, known: Vec<String>, owner_requests: Option<String>, first_request_id: Option<String>,
    life: Option<String>, closed_as: Option<String>, ended_at: Option<String>,
    readiness: Option<String>, has_brief: Option<bool>, canonical: Option<TicketRef>,
    waits_for: Option<TicketRef>, waits_count: Option<String>, holder: Option<Holder>,
    owner_can_start: Option<bool>, release_hold: Option<String>, gates: Option<GateCounts>,
    can_complete: Option<bool>, can_pick_up: Option<bool>,
);
record!(Holder;
    name: Option<String>, is_owner: bool, phase: String, last_sign_at: Option<String>,
    quiet_after: Option<String>, waiting: Option<String>, progress: Option<String>,
);
record!(GateCounts; required: String, open: String, passed: String, failed: String);
record!(TicketRef; id: String, project_id: String, key: String, title: String, status_name: String, status_category: String);
record!(Reason; text: String, actor: Option<String>, at: Option<String>);
record!(TriageStay;
    id: String, project_id: String, triage_id: String, ticket: Option<TicketRef>,
    joined_at: String, join_reason: Option<String>, exited_at: Option<String>,
    exit_reason: Option<String>, actor: Option<String>,
);
record!(Batch;
    id: String, project_id: String, triage_id: String, name: Option<String>, phase: String,
    state: String, member_count: String, created_at: String, submitted_at: Option<String>,
    finished_at: Option<String>,
);
record!(BatchDetail;
    summary: Batch, reason: Option<String>, members: Vec<BatchMember>,
    more_members: Option<String>, dispatch: Option<Reason>, disposition: Option<Reason>,
    facts: Vec<Fact>,
);
record!(BatchMember; ticket: Option<TicketRef>, state: String, verdict: Option<String>, reason: Option<String>);
record!(TicketHealth;
    task_id: String, project_id: String, warnings: Vec<Reason>, wait: Option<Reason>,
    wait_due_at: Option<String>, check_open: bool, last_sign_at: Option<String>,
    quiet_after: Option<String>, conversations: Vec<Conversation>,
);
record!(Conversation; label: Option<String>, provider: String, role: Option<String>, lifecycle: String, observation: String);
record!(Submission;
    id: String, project_id: String, task_id: String, is_current: bool, kind: String,
    author: Option<String>, created_at: String, file_count: String, check_count: String,
    has_playtest: bool,
);
record!(SubmissionDetail;
    summary: Submission, decision: Option<Reason>, files: Vec<FilePointer>, checks: Vec<Check>,
    measures: Vec<Measure>, playtest: Option<Playtest>, sources: Vec<SourceRun>, facts: Vec<Fact>,
);
record!(FilePointer; attachment_id: Option<String>, name: String, version: Option<String>, sha256: Option<String>, availability: String, role: Option<String>);
record!(Check; name: String, result: String, detail: Option<String>);
record!(Measure; name: String, unit: Option<String>, before: Option<String>, after: Option<String>, limit: Option<String>);
record!(Playtest; scenario: Option<String>, build: Option<String>, version: Option<String>, platform: Option<String>, files: Vec<FilePointer>);
record!(SourceRun;
    id: String, project_id: String, task_id: String, submission_id: Option<String>, state: String,
    kind: String, result: Option<String>, started_at: Option<String>, finished_at: Option<String>,
    facts: Vec<Fact>,
);
record!(EarlierFile;
    id: String, project_id: String, task_id: String, revision: String, name: String,
    size: Option<String>, description: Option<String>, added_at: Option<String>,
    unlinked_at: Option<String>, can_restore: bool, reason: Option<String>,
);
record!(Fact; name: String, value: String);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteParent {
    Ticket,
    Triage,
}

record!(NoteDetail;
    id: String, project_id: String, parent: NoteParent, parent_id: String, author: String,
    origin: String, created_at: String, purpose: Option<String>, action_requested: Option<String>,
    reply_state: Option<String>, text: String, content_json: Option<String>,
    content_verified: bool, is_own: bool, revision_state: Option<String>,
    revisions: Vec<NoteRevision>, more_revisions: bool, related: Vec<TicketRef>,
    files: Vec<FilePointer>, request_id: Option<String>,
);
record!(NoteRevision; id: String, kind: String, text: String, content_json: Option<String>, author: String, created_at: String);
record!(Delivery;
    id: String, message_id: String, recipient: Option<String>, role: Option<String>,
    state: String, created_at: String, queued_at: Option<String>, acknowledged_at: Option<String>,
    addressed_at: Option<String>, waived_at: Option<String>, steps: Vec<Reason>,
);
