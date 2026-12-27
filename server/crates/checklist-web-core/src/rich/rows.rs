use super::*;

macro_rules! row {
    ($ty:ty, $family:literal, |$value:ident, $scope:ident| $valid:expr) => {
        impl Row for $ty {
            fn key(&self) -> (&str, &str, &str) {
                (&self.project_id, $family, &self.id)
            }

            fn valid(&self, scope: &Scope) -> bool {
                let ($value, $scope) = (self, scope);
                id_valid(&self.id) && scope.includes(&self.project_id) && $valid
            }
        }
    };
}

row!(Epic, "epic", |r, _scope| {
    id_valid(&r.key)
        && revision(&r.revision)
        && decimal(&r.ticket_count)
        && r.completed_count.as_deref().is_none_or(|c| {
            decimal(c) && c.parse::<u64>().ok() <= r.ticket_count.parse::<u64>().ok()
        })
});

row!(Triage, "triage", |r, _scope| {
    id_valid(&r.key)
        && revision(&r.revision)
        && decimal(&r.member_count)
        && (matches!(r.status_state, TriageStatus::Empty) == (r.member_count == "0"))
        && (matches!(r.status_state, TriageStatus::Uniform) == r.status_name.is_some())
        && r.status_counts
            .as_deref()
            .is_none_or(|c| ticket_records::status_counts_valid(c, &r.member_count, true))
        && r.matched_counts
            .as_deref()
            .is_none_or(|c| ticket_records::status_counts_valid(c, &r.member_count, false))
        && r.orchestration
            .as_ref()
            .is_none_or(|o| id_valid(&o.state) && ticket_records::optional_timestamp(&o.started_at))
        && ticket_records::optional_timestamp(&r.created_at)
});

row!(Attempt, "attempt", |r, scope| {
    scope.parent(&r.task_id)
        && revision(&r.revision)
        && matches!(
            r.phase.as_str(),
            "implementation" | "review" | "verification" | "implement" | "work"
        )
        && id_valid(&r.state)
        && optional_id(&r.parent_attempt_id)
        && optional_id(&r.provider)
        && ticket_records::optional_timestamp(&r.quiet_since)
});

row!(Relation, "relation", |r, scope| {
    scope.parent(&r.task_id)
        && revision(&r.revision)
        && (r.source_id == r.task_id || r.target_id == r.task_id)
        && r.source_id != r.target_id
        && id_valid(&r.source_id)
        && id_valid(&r.target_id)
        && id_valid(&r.target_key)
        && id_valid(&r.relation)
        && id_valid(&r.state)
        && r.other.as_ref().is_none_or(|o| {
            ticket_records::ticket_ref_valid(o, &r.project_id)
                && o.id != r.task_id
                && (o.id == r.source_id || o.id == r.target_id)
        })
});

row!(Attachment, "attachment", |r, scope| {
    scope.parent(&r.task_id)
        && revision(&r.version)
        && r.sha256.as_deref().is_none_or(digest)
        && r.preview
            .as_ref()
            .is_none_or(|preview| revision(&preview.version) && digest(&preview.sha256))
        && id_valid(&r.availability)
        && r.revision.as_deref().is_none_or(revision)
        && r.size.as_deref().is_none_or(decimal)
        && ticket_records::optional_timestamp(&r.cleaned_at)
        && ticket_records::optional_timestamp(&r.added_at)
});

impl Row for History {
    fn key(&self) -> (&str, &str, &str) {
        let kind = match self.kind {
            HistoryKind::Event => "event",
            HistoryKind::Message => "message",
        };
        (&self.project_id, kind, &self.id)
    }

    fn valid(&self, scope: &Scope) -> bool {
        id_valid(&self.id) && scope.includes(&self.project_id) && history_valid(self, scope)
    }
}

fn history_valid(r: &History, scope: &Scope) -> bool {
    let parent_ok = match (&r.task_id, &r.triage_id) {
        (Some(task), None) => scope.parent(task),
        (None, Some(triage)) => scope.parent(triage),
        _ => false,
    };
    parent_ok
        && id_valid(&r.event)
        && id_valid(&r.origin)
        && preview_valid(&r.text_preview, r.truncated)
        && r.revision_state
            .as_deref()
            .is_none_or(|s| matches!(s, "corrected" | "retracted"))
        && r.related
            .as_deref()
            .is_none_or(|rel| ticket_records::related_tickets_valid(rel, &r.project_id))
}

row!(Computer, "machine", |r, _scope| decimal(&r.session_count));

row!(Agent, "session", |r, scope| {
    optional_id(&r.machine_id)
        && scope
            .machine_id
            .as_ref()
            .is_none_or(|m| r.machine_id.as_ref() == Some(m))
        && id_valid(&r.provider)
        && id_valid(&r.lifecycle)
        && id_valid(&r.role)
        && matches!(r.observation.as_str(), "observed" | "unknown")
});

row!(Received, "receipt", |r, scope| {
    scope.parent(&r.session_id)
        && optional_id(&r.task_id)
        && id_valid(&r.message_id)
        && id_valid(&r.origin)
        && id_valid(&r.kind)
        && id_valid(&r.delivery_state)
        && preview_valid(&r.text_preview, r.truncated)
});

row!(Taxon, "taxonomy", |r, _scope| {
    revision(&r.revision)
        && signed(&r.sort_order)
        && r.category.as_deref().is_none_or(category_valid)
});

row!(Facet, "facet", |_r, _scope| true);

row!(TicketSummary, "ticket", |r, _scope| {
    id_valid(&r.key)
        && revision(&r.revision)
        && id_valid(&r.status_id)
        && category_valid(&r.status_category)
        && id_valid(&r.readiness)
        && optional_id(&r.epic_id)
        && optional_id(&r.triage_id)
        && r.order.as_deref().is_none_or(signed)
        && bounded_unique(r.tags.iter().map(|tag| tag.id.as_str()), 1000)
        && active_attempt_valid(r)
        && ticket_summary_extras_valid(r)
        && r.source
            .as_ref()
            .is_none_or(integrations::ticket_source_valid)
});

fn ticket_summary_extras_valid(r: &TicketSummary) -> bool {
    r.waits_for
        .as_ref()
        .is_none_or(|w| ticket_records::ticket_ref_valid(w, &r.project_id))
        && r.waits_count.as_deref().is_none_or(decimal)
        && r.waits_ids
            .as_deref()
            .is_none_or(ticket_records::waits_ids_valid)
        && r.request_count.as_deref().is_none_or(decimal)
        && r.file_count.as_deref().is_none_or(decimal)
        && ticket_records::optional_timestamp(&r.entered_at)
        && ticket_records::optional_timestamp(&r.created_at)
        && optional_id(&r.planned_kind)
        && ticket_records::optional_timestamp(&r.quiet_after)
}

/// The active attempt's wait and progress are bounded previews; the truncation
/// flag travels with progress and marks a full 200-character preview.
fn active_attempt_valid(r: &TicketSummary) -> bool {
    let progress = r.active_progress.as_deref();
    r.waiting_for_resource.as_deref().is_none_or(active_text)
        && progress.is_none_or(active_text)
        && progress.is_some() == r.active_progress_truncated.is_some()
        && (r.active_progress_truncated != Some(true)
            || progress.is_some_and(|text| text.chars().count() == ACTIVE_TEXT_CHARS))
}

const ACTIVE_TEXT_CHARS: usize = 200;

fn active_text(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= ACTIVE_TEXT_CHARS
}

row!(RequestSummary, "request", |r, _scope| {
    requests::summary(r)
        && revision(&r.revision)
        && revision(&r.form_revision)
        && optional_id(&r.task_id)
        && optional_id(&r.target_id)
        && optional_id(&r.round_id)
        && (matches!(r.kind, RequestKind::Media) == (r.target_id.is_some() && r.round_id.is_some()))
        && r.originals
            .as_deref()
            .is_none_or(|rows| matches!(r.kind, RequestKind::Media) && originals_valid(rows))
        && r.review
            .as_ref()
            .is_none_or(|review| matches!(r.kind, RequestKind::Media) && review_valid(review))
});

pub(super) fn originals_valid(rows: &[MediaOriginal]) -> bool {
    bounded_unique(rows.iter().map(|row| row.reference_id.as_str()), 64)
        && rows
            .iter()
            .all(|row| revision(&row.version) && digest(&row.sha256) && decimal(&row.size))
        && rows.iter().all(|row| {
            row.candidate.is_none_or(|place| (1..=8).contains(&place))
                && row
                    .reference
                    .as_ref()
                    .is_none_or(|slot| slot.place > 0 && slot.label.chars().count() <= 120)
        })
}

fn review_valid(review: &MediaReview) -> bool {
    let title = review.round_title.as_ref();
    title.is_none_or(|title| title.chars().count() <= 512)
        && review.candidates.is_none_or(|count| count <= 8)
        && review
            .frame_rate
            .is_none_or(|rate| (1.0..=240.0).contains(&rate))
        && review.suggestion.as_ref().is_none_or(|advice| {
            matches!(
                advice.disposition.as_str(),
                "accepted" | "changes_requested" | "needs_look"
            ) && matches!(advice.source.as_str(), "agent" | "check")
                && advice.note.chars().count() <= 4000
        })
}

pub(super) fn category_valid(category: &str) -> bool {
    matches!(
        category,
        "queued"
            | "active"
            | "review"
            | "blocked"
            | "parked"
            | "done"
            | "canceled"
            | "cancelled"
            | "completed"
            | "ready"
            | "draft"
            | "in_progress"
            | "in_review"
            | "working"
            | "unknown"
    )
}

fn preview_valid(text: &str, truncated: bool) -> bool {
    let count = text.chars().count();
    count <= 2048 && (!truncated || count == 2048)
}
