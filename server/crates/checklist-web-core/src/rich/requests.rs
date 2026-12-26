use super::*;

pub(super) const ACTIONS: &[&str] = &[
    "answer",
    "partial",
    "clarification",
    "cannot_do",
    "snooze",
    "unsnooze",
    "cancel",
];

fn known(values: &[String], choices: &[&str]) -> bool {
    bounded_unique(values.iter().map(String::as_str), choices.len())
        && values.iter().all(|s| choices.contains(&s.as_str()))
}

pub(super) fn summary(row: &RequestSummary) -> bool {
    row.purpose
        .as_deref()
        .is_none_or(|v| matches!(v, "question" | "review" | "notice"))
        && row
            .withheld
            .as_ref()
            .is_none_or(|w| known(w, &["ticket", "requester"]))
}

fn valid_page<T>(p: &Page<T>, s: &Scope) -> bool {
    p.schema_version == 1
        && s.project_id.is_some()
        && s.parent_id.is_some()
        && p.project_id == s.project_id
        && p.parent_id == s.parent_id
        && p.rows.len() <= 50
        && pagination(p.rows.len(), p.has_more, &p.next_cursor)
}

fn file(row: &RequestFile) -> bool {
    id_valid(&row.attachment_id)
        && id_valid(&row.task_id)
        && row.version.as_deref().is_none_or(revision)
        && row.sha256.as_deref().is_none_or(digest)
        && row.form_revision.as_deref().is_none_or(revision)
        && row.size.as_deref().is_none_or(decimal)
        && (!row.kept || (row.version.is_some() && row.sha256.is_some()))
}

pub(super) fn files(body: &str, selected: &str) -> Decoded {
    decode::<FilePage>(body, selected, PAGE_BYTES, |p, s| {
        valid_page(&p.page, s)
            && s.kind.as_ref() == Some(&p.kind)
            && matches!(
                p.kind.as_str(),
                "submitted" | "earlier_request" | "earlier_review"
            )
            && unique(
                p.page.rows.iter().map(|r| {
                    (
                        &r.attachment_id,
                        &r.version,
                        &r.form_revision,
                        &r.recorded_at,
                    )
                }),
                50,
            )
            && p.page.rows.iter().all(file)
    })
}

fn receivers(rows: &[AnswerRecipient], withheld: &[String]) -> bool {
    let hidden = withheld.iter().any(|w| w == "recipients");
    unique(rows.iter().map(|row| &row.place), 50)
        && rows.iter().all(|r| {
            revision(&r.place)
                && (!hidden || r.name.is_none())
                && matches!(
                    r.state.as_str(),
                    "queued"
                        | "acknowledged"
                        | "addressed"
                        | "delivered"
                        | "failed"
                        | "unknown"
                        | "saved_for_pickup"
                )
        })
}

pub(super) fn recipients(body: &str, selected: &str) -> Decoded {
    decode::<RecipientPage>(body, selected, SMALL_PAGE_BYTES, |p, s| {
        valid_page(&p.page, s)
            && s.parent(&p.request_id)
            && id_valid(&p.answer_id)
            && s.answer_id.as_ref() == Some(&p.answer_id)
            && known(&p.withheld, &["recipients"])
            && receivers(&p.page.rows, &p.withheld)
    })
}

pub(super) fn result(word: &str, kind: &str) -> bool {
    matches!(
        (kind, word),
        (
            "approval",
            "approved" | "changes_requested" | "declined" | "not_checked"
        ) | ("check", "passed" | "failed" | "declined" | "not_checked")
    )
}

fn answer(row: &Answer, revisions: &BTreeSet<&str>, withheld: &[String]) -> bool {
    let Some(subset) = &row.recipients else {
        return false;
    };
    let form = match row.form.as_deref() {
        Some("kept") => revisions.contains(row.form_revision.as_str()),
        Some("not_kept" | "too_large") => true,
        _ => false,
    };
    form && subset.len() <= 3
        && receivers(subset, withheld)
        && row.recipient_total.as_deref().is_some_and(decimal)
        && matches!(
            row.action.as_deref(),
            Some("answered" | "send" | "clarify" | "clarification" | "cannot_do")
        )
        && row.values.iter().all(|v| {
            v.result
                .as_deref()
                .is_none_or(|v| result(v, "approval") || result(v, "check"))
        })
}

fn history(rows: &[Answer], forms: &[AnswerForm], withheld: &[String]) -> bool {
    let revisions: BTreeSet<_> = forms.iter().map(|f| f.revision.as_str()).collect();
    revisions.len() == forms.len()
        && forms.iter().all(|f| {
            revision(&f.revision)
                && bounded_unique(f.fields.iter().map(|v| v.id.as_str()), 60)
                && f.fields.iter().all(detail::valid_field)
        })
        && bounded_unique(rows.iter().map(|r| r.id.as_str()), 50)
        && rows
            .iter()
            .all(|a| detail::valid_answer(a) && answer(a, &revisions, withheld))
}

pub(super) fn answers(body: &str, selected: &str) -> Decoded {
    decode::<AnswerPage>(body, selected, PAGE_BYTES, |p, s| {
        valid_page(&p.page, s)
            && known(&p.withheld, &["recipients"])
            && history(&p.page.rows, &p.forms, &p.withheld)
    })
}

pub(super) fn extended(d: &RequestDetail) -> bool {
    let Some(w) = &d.withheld else {
        return d.protected.is_none()
            && d.actions.is_none()
            && d.forms.is_none()
            && !matches!(d.summary.status, RequestStatus::Canceled);
    };
    known(w, &["ticket", "requester", "recipients", "files"])
        && d.protected.is_some()
        && d.form_identity.as_deref().is_some_and(digest)
        && d.answer_total.as_deref().is_some_and(decimal)
        && actions_and_files(d)
        && d.forms.as_ref().is_some_and(|f| history(&d.answers, f, w))
}

fn actions_and_files(d: &RequestDetail) -> bool {
    d.actions.as_ref().is_some_and(|a| {
        known(a, ACTIONS)
            && (!matches!(
                d.summary.status,
                RequestStatus::Canceled | RequestStatus::Answered
            ) || a.is_empty())
    }) && d
        .files
        .as_ref()
        .is_none_or(|v| v.len() <= 1 && v.iter().all(file))
        && d.file_totals.as_ref().is_none_or(|v| {
            decimal(&v.submitted) && decimal(&v.earlier_request) && decimal(&v.earlier_review)
        })
}
