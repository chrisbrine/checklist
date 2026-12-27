use super::*;

pub(super) fn push_unique(list: &mut Vec<&'static str>, item: &'static str) {
    if !list.contains(&item) {
        list.push(item);
    }
}

pub(super) fn event_families(kind: ReadKind) -> &'static [&'static str] {
    use ReadKind::*;
    match kind {
        Attachments => &["task", "ticket", "attachment", "object", "import_receipt"],
        Attempts => &["task", "ticket", "attempt", "session", "import_receipt"],
        Review => &[
            "task",
            "ticket",
            "review",
            "finding",
            "manifest",
            "review_request",
            "batch",
            "import_receipt",
        ],
        Relations => &["task", "ticket", "relation", "project", "import_receipt"],
        Roster | Agents => &[
            "session",
            "machine",
            "project",
            "task",
            "ticket",
            "triage",
            "group",
            "attempt",
        ],
        Received => &[
            "task",
            "ticket",
            "message",
            "delivery",
            "session",
            "import_receipt",
        ],
        WorkspaceActivity => &[
            "task",
            "ticket",
            "message",
            "delivery",
            "conversation",
            "session",
            "import_receipt",
        ],
        _ => record_or_workspace_families(kind),
    }
}

pub(super) fn validator_families(kind: ReadKind) -> Vec<&'static str> {
    let mut list = event_families(kind).to_vec();
    for extra in validator_only_families(kind) {
        push_unique(&mut list, extra);
    }
    list
}

fn validator_only_families(kind: ReadKind) -> &'static [&'static str] {
    use ReadKind::*;
    match kind {
        Tickets | Triages => &[
            "request",
            "human_request",
            "attachment",
            "object",
            "relation",
        ],
        Relations => &["status"],
        Review => &["session"],
        _ => &[],
    }
}

fn record_or_workspace_families(kind: ReadKind) -> &'static [&'static str] {
    use ReadKind::*;
    match kind {
        TriageStays => &[
            "triage",
            "group",
            "task",
            "ticket",
            "batch",
            "status",
            "import_receipt",
        ],
        TriageBatches | BatchDetail => &[
            "triage",
            "group",
            "task",
            "ticket",
            "batch",
            "status",
            "review",
            "finding",
            "import_receipt",
        ],
        TicketRequests => &[
            "request",
            "human_request",
            "attachment",
            "task",
            "ticket",
            "import_receipt",
        ],
        TicketHealth => &["task", "ticket", "attempt", "session", "project"],
        Submissions | SubmissionDetail => &[
            "task",
            "ticket",
            "manifest",
            "attachment",
            "object",
            "review",
            "batch",
            "import_receipt",
        ],
        EarlierFiles => &["task", "ticket", "attachment", "object", "import_receipt"],
        TicketSources | Note | NoteDeliveries => &[],
        _ => workspace_families(kind),
    }
}

fn workspace_families(kind: ReadKind) -> &'static [&'static str] {
    use ReadKind::*;
    match kind {
        Tickets => &[
            "task",
            "ticket",
            "project",
            "tag",
            "status",
            "epic",
            "triage",
            "group",
            "message",
            "attempt",
            "session",
            "taxonomy",
            "import_receipt",
            "integration",
        ],
        Triages => &[
            "task",
            "ticket",
            "triage",
            "group",
            "status",
            "tag",
            "project",
            "taxonomy",
            "attempt",
            "session",
            "import_receipt",
        ],
        Epics => &[
            "task",
            "ticket",
            "epic",
            "group",
            "project",
            "status",
            "import_receipt",
        ],
        History => &[
            "task",
            "ticket",
            "triage",
            "group",
            "message",
            "delivery",
            "conversation",
            "session",
            "import_receipt",
        ],
        _ => requests::event_families(kind),
    }
}

pub(super) fn agent_families(kind: ReadKind) -> &'static [&'static str] {
    match kind {
        ReadKind::Roster => &["computers", "current", "sessions"],
        ReadKind::Agents => &["current", "sessions"],
        ReadKind::Received => &["received", "sessions"],
        ReadKind::Tickets
        | ReadKind::Triages
        | ReadKind::Attempts
        | ReadKind::History
        | ReadKind::WorkspaceActivity => &["sessions"],
        _ => &[],
    }
}
