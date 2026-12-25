//! Review types, rounds, the round header and the counts of the shared Media review page (CL-860).
//! The rules are those of docs/server/shared-ui-design.md, section "Checks in checklist-web-core".
use super::{detail::decode_detail, *};

const TITLE_CHARS: usize = 512;
const LABEL_CHARS: usize = 120;
const LONG_CHARS: usize = 16_000;
/// One reply carries at most this many directions and destinations of a receipt. A cursor leads to the rest.
const LIST_PART: usize = 50;

pub(super) fn within(text: &str, max: usize) -> bool {
    text.chars().count() <= max
}

pub(super) fn title_valid(text: &str) -> bool {
    within(text, TITLE_CHARS)
}

pub(super) fn label_valid(text: &str) -> bool {
    within(text, LABEL_CHARS)
}

pub(super) fn long_valid(text: &str) -> bool {
    within(text, LONG_CHARS)
}

fn number(value: &str) -> Option<u64> {
    decimal(value).then(|| value.parse().ok()).flatten()
}

pub(super) fn disposition_valid(state: &str) -> bool {
    decided(state) || matches!(state, "pending" | "stale")
}

/// What an agent can suggest and the owner can decide.
pub(super) fn decided(state: &str) -> bool {
    matches!(
        state,
        "accepted" | "changes_requested" | "needs_look" | "excluded"
    )
}

pub(super) fn task_valid(task: &Option<MediaTask>) -> bool {
    task.as_ref().is_none_or(ticket_valid)
}

fn ticket_valid(task: &MediaTask) -> bool {
    id_valid(&task.id)
        && optional_id(&task.key)
        && task.title.as_deref().is_none_or(title_valid)
        && task.status_name.as_deref().is_none_or(title_valid)
}

row!(MediaType, "media_type", |r, _scope| {
    revision(&r.revision)
        && title_valid(&r.title)
        && matches!(r.state.as_str(), "draft" | "adopted" | "retired")
        && (!r.enabled || r.state == "adopted")
});

row!(MediaRound, "media_round", |r, _scope| {
    revision(&r.revision)
        && id_valid(&r.type_id)
        && title_valid(&r.type_title)
        && title_valid(&r.title)
        && task_valid(&r.task)
        && waiting_valid(r)
});

fn waiting_valid(round: &MediaRound) -> bool {
    let (Some(items), Some(waiting)) = (number(&round.item_count), number(&round.waiting_count))
    else {
        return false;
    };
    match round.state.as_str() {
        "draft" | "open" => waiting <= items,
        "closed" | "canceled" | "archived" => waiting == 0,
        _ => false,
    }
}

pub(super) fn types(body: &str, selected: &str) -> Decoded {
    page::<MediaType>(body, selected, SMALL_PAGE_BYTES)
}

pub(super) fn rounds(body: &str, selected: &str) -> Decoded {
    page::<MediaRound>(body, selected, SMALL_PAGE_BYTES)
}

pub(super) fn round(body: &str, selected: &str) -> Decoded {
    decode_detail::<MediaRoundDetail>(body, selected, |round, scope| {
        round.summary.valid(scope)
            && scope.parent(&round.summary.id)
            && layout_valid(round)
            && long_valid(&round.rubric)
            && directions_valid(round, scope)
            && optional_id(&round.predecessor_round_id)
            && round.cancel_reason.as_deref().is_none_or(|reason| {
                long_valid(reason)
                    && matches!(round.summary.state.as_str(), "canceled" | "archived")
            })
            && result_valid(&round.result, scope)
    })
}

fn layout_valid(round: &MediaRoundDetail) -> bool {
    let MediaRoundDetail {
        layout,
        fields,
        slots,
        ..
    } = round;
    let named = |id: &String| slots.iter().any(|slot| slot.id == *id);
    matches!(
        layout.kind.as_str(),
        "generic" | "image_compare" | "video_compare" | "audio_compare" | "text_compare"
    ) && layout
        .frame_rate
        .is_none_or(|rate| (1.0..=240.0).contains(&rate))
        && optional_id(&layout.frame_rate_field_id)
        && layout.primary_slot_id.as_ref().is_none_or(named)
        && layout.reference_slot_ids.iter().all(named)
        && bounded_unique(layout.reference_slot_ids.iter().map(String::as_str), 8)
        && bounded_unique(fields.iter().map(|field| field.id.as_str()), 20)
        && fields.iter().all(field_valid)
        && bounded_unique(slots.iter().map(|slot| slot.id.as_str()), 8)
        && slots
            .iter()
            .all(|slot| label_valid(&slot.label) && id_valid(&slot.kind))
}

fn field_valid(field: &MediaField) -> bool {
    label_valid(&field.label)
        && id_valid(&field.kind)
        && field.choices.len() <= 64
        && field.choices.iter().all(|choice| title_valid(choice))
}

/// The first part of a list says how many there are. Without a cursor it is the whole list, unless this reply is a later part.
fn part_valid(count: &str, shown: usize, more: &Option<String>, is_later: bool) -> bool {
    let Some(count) = number(count) else {
        return false;
    };
    let shown_count = shown as u64;
    shown <= LIST_PART
        && count >= shown_count
        && more
            .as_deref()
            .is_none_or(|cursor| shown > 0 && cursor_valid(cursor))
        && (more.is_some() || is_later || count == shown_count)
}

fn directions_valid(round: &MediaRoundDetail, scope: &Scope) -> bool {
    let rows = &round.directions;
    part_valid(
        &round.direction_count,
        rows.len(),
        &round.more_directions,
        scope.part.as_deref() == Some("directions"),
    ) && bounded_unique(rows.iter().map(|row| row.id.as_str()), LIST_PART)
        && rows.iter().all(|row| {
            matches!(row.kind.as_str(), "rubric" | "direction" | "project") && long_valid(&row.text)
        })
}

fn result_valid(result: &MediaResult, scope: &Scope) -> bool {
    let tickets = &result.tickets;
    part_valid(
        &result.ticket_count,
        tickets.len(),
        &result.more_tickets,
        scope.part.as_deref() == Some("tickets"),
    ) && (result.sent_at.is_some() || tickets.is_empty())
        && bounded_unique(tickets.iter().map(|ticket| ticket.id.as_str()), LIST_PART)
        && tickets.iter().all(ticket_valid)
        && decimal(&result.unsent)
        && decimal(&result.without_ticket)
}

pub(super) fn counts_valid(counts: &MediaCounts) -> bool {
    let states = [
        &counts.pending,
        &counts.accepted,
        &counts.changes_requested,
        &counts.needs_look,
        &counts.stale,
        &counts.excluded,
    ];
    let sum = states
        .into_iter()
        .try_fold(0_u64, |sum, count| sum.checked_add(number(count)?));
    let total = number(&counts.total);
    total.is_some()
        && sum == total
        && number(&counts.shown).is_some_and(|shown| Some(shown) <= total)
}

pub(super) fn counts(body: &str, selected: &str) -> Decoded {
    decode_detail::<MediaCountsDetail>(body, selected, |detail, scope| {
        scope.includes(&detail.project_id)
            && scope.parent(&detail.round_id)
            && counts_valid(&detail.counts)
            && detail.item.as_ref().map(|item| &item.id) == scope.object_id.as_ref()
    })
}
