//! Wasm decoders for the 11 new shared Tickets, Epics and Triages read routes (CL-913).
use super::{detail::decode_detail, ticket_records::*, *};

row!(TriageStay, "triage_stay", |r, scope| {
    scope.parent(&r.triage_id)
        && timestamp_valid(&r.joined_at)
        && optional_timestamp(&r.exited_at)
        && r.ticket
            .as_ref()
            .is_none_or(|t| ticket_ref_valid(t, &r.project_id))
});

fn batch_fields_valid(b: &Batch, scope: &Scope) -> bool {
    id_valid(&b.id)
        && scope.includes(&b.project_id)
        && id_valid(&b.triage_id)
        && id_valid(&b.phase)
        && id_valid(&b.state)
        && decimal(&b.member_count)
        && timestamp_valid(&b.created_at)
        && optional_timestamp(&b.submitted_at)
        && optional_timestamp(&b.finished_at)
}

row!(Batch, "batch", |r, scope| {
    batch_fields_valid(r, scope) && scope.parent(&r.triage_id)
});

row!(EarlierFile, "earlier_file", |r, scope| {
    scope.parent(&r.task_id)
        && revision(&r.revision)
        && r.size.as_deref().is_none_or(decimal)
        && optional_timestamp(&r.added_at)
        && optional_timestamp(&r.unlinked_at)
});

row!(SourceRun, "source_run", |r, scope| {
    scope.parent(&r.task_id)
        && optional_id(&r.submission_id)
        && id_valid(&r.state)
        && id_valid(&r.kind)
        && optional_timestamp(&r.started_at)
        && optional_timestamp(&r.finished_at)
        && facts_valid(&r.facts)
});

row!(Submission, "submission", |r, scope| {
    scope.parent(&r.task_id)
        && matches!(r.kind.as_str(), "files" | "decision")
        && timestamp_valid(&r.created_at)
        && decimal(&r.file_count)
        && decimal(&r.check_count)
});

pub(super) fn triage_stays(body: &str, selected: &str) -> Decoded {
    page::<TriageStay>(body, selected, SMALL_PAGE_BYTES)
}

pub(super) fn triage_batches(body: &str, selected: &str) -> Decoded {
    page::<Batch>(body, selected, SMALL_PAGE_BYTES)
}

pub(super) fn batch_detail(body: &str, selected: &str) -> Decoded {
    decode_detail::<BatchDetail>(body, selected, |d, scope| {
        batch_fields_valid(&d.summary, scope)
            && scope.parent(&d.summary.id)
            && d.members.len() <= MAX_ROWS
            && d.more_members
                .as_deref()
                .is_none_or(|c| !d.members.is_empty() && cursor_valid(c))
            && d.members.iter().all(|m| {
                id_valid(&m.state)
                    && m.ticket
                        .as_ref()
                        .is_none_or(|t| ticket_ref_valid(t, &d.summary.project_id))
            })
            && d.dispatch.as_ref().is_none_or(reason_valid)
            && d.disposition.as_ref().is_none_or(reason_valid)
            && facts_valid(&d.facts)
    })
}

pub(super) fn ticket_requests(body: &str, selected: &str) -> Decoded {
    decode::<Page<RequestSummary>>(body, selected, SMALL_PAGE_BYTES, |p, scope| {
        scope.project_id.is_some()
            && scope.parent_id.is_some()
            && page_valid(p, scope, |row| {
                row.valid(scope)
                    && matches!(row.kind, RequestKind::Request)
                    && row.task_id == scope.parent_id
            })
    })
}

pub(super) fn ticket_health(body: &str, selected: &str) -> Decoded {
    decode_detail::<TicketHealth>(body, selected, |d, scope| {
        scope.includes(&d.project_id)
            && scope.parent(&d.task_id)
            && d.warnings.len() <= MAX_WARNINGS
            && d.warnings.iter().all(reason_valid)
            && d.wait.as_ref().is_none_or(reason_valid)
            && optional_timestamp(&d.wait_due_at)
            && optional_timestamp(&d.last_sign_at)
            && optional_timestamp(&d.quiet_after)
            && d.conversations.len() <= MAX_CONVERSATIONS
            && d.conversations.iter().all(conversation_valid)
    })
}

fn conversation_valid(c: &Conversation) -> bool {
    id_valid(&c.provider)
        && optional_id(&c.role)
        && id_valid(&c.lifecycle)
        && matches!(c.observation.as_str(), "observed" | "unknown")
}

pub(super) fn earlier_files(body: &str, selected: &str) -> Decoded {
    page::<EarlierFile>(body, selected, SMALL_PAGE_BYTES)
}

pub(super) fn ticket_sources(body: &str, selected: &str) -> Decoded {
    page::<SourceRun>(body, selected, SMALL_PAGE_BYTES)
}

pub(super) fn submissions(body: &str, selected: &str) -> Decoded {
    page::<Submission>(body, selected, PAGE_BYTES)
}

pub(super) fn submission_detail(body: &str, selected: &str) -> Decoded {
    decode_detail::<SubmissionDetail>(body, selected, |d, scope| {
        d.summary.valid(scope)
            && scope.object_id.as_deref() == Some(d.summary.id.as_str())
            && d.decision.as_ref().is_none_or(reason_valid)
            && d.files.len() <= MAX_SUBMISSION_FILES
            && d.files.iter().all(file_pointer_valid)
            && d.checks.len() <= MAX_CHECKS
            && d.measures.len() <= MAX_MEASURES
            && d.playtest.as_ref().is_none_or(playtest_valid)
            && bounded_unique(d.sources.iter().map(|s| s.id.as_str()), MAX_SOURCE_RUNS)
            && d.sources.iter().all(|s| s.valid(scope))
            && facts_valid(&d.facts)
    })
}

fn playtest_valid(p: &Playtest) -> bool {
    p.files.len() <= MAX_SUBMISSION_FILES && p.files.iter().all(file_pointer_valid)
}

pub(super) fn note_detail(body: &str, selected: &str) -> Decoded {
    decode_detail::<NoteDetail>(body, selected, |d, scope| {
        id_valid(&d.id)
            && scope.includes(&d.project_id)
            && scope.parent(&d.id)
            && matches!(d.parent, NoteParent::Ticket | NoteParent::Triage)
            && id_valid(&d.parent_id)
            && id_valid(&d.origin)
            && timestamp_valid(&d.created_at)
            && d.content_json.as_deref().is_none_or(content_json_valid)
            && d.revision_state
                .as_deref()
                .is_none_or(|s| matches!(s, "corrected" | "retracted"))
            && note_nested_valid(d)
    })
}

fn note_nested_valid(d: &NoteDetail) -> bool {
    bounded_unique(d.revisions.iter().map(|r| r.id.as_str()), MAX_REVISIONS)
        && d.revisions.iter().all(|r| {
            matches!(r.kind.as_str(), "correction" | "retraction")
                && timestamp_valid(&r.created_at)
                && r.content_json.as_deref().is_none_or(content_json_valid)
        })
        && related_tickets_valid(&d.related, &d.project_id)
        && d.files.len() <= MAX_SUBMISSION_FILES
        && d.files.iter().all(file_pointer_valid)
        && optional_id(&d.request_id)
}

pub(super) fn note_deliveries(body: &str, selected: &str) -> Decoded {
    decode::<Page<Delivery>>(body, selected, SMALL_PAGE_BYTES, |p, scope| {
        p.schema_version == 1
            && scope.project_id.is_some()
            && scope.parent_id.is_some()
            && p.project_id == scope.project_id
            && p.parent_id == scope.parent_id
            && pagination(p.rows.len(), p.has_more, &p.next_cursor)
            && bounded_unique(p.rows.iter().map(|d| d.id.as_str()), MAX_ROWS)
            && p.rows.iter().all(|d| delivery_valid(d, scope))
    })
}

fn delivery_valid(d: &Delivery, scope: &Scope) -> bool {
    id_valid(&d.id)
        && scope.parent(&d.message_id)
        && optional_id(&d.role)
        && delivery_state_valid(&d.state)
        && timestamp_valid(&d.created_at)
        && optional_timestamp(&d.queued_at)
        && optional_timestamp(&d.acknowledged_at)
        && optional_timestamp(&d.addressed_at)
        && optional_timestamp(&d.waived_at)
        && d.steps.len() <= MAX_DELIVERY_STEPS
        && d.steps.iter().all(reason_valid)
}
