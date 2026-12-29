//! The items of a review round, one item with its advice, and the past approved examples (CL-860).
use super::{
    detail::decode_detail,
    media::{
        counts_valid, decided, disposition_valid, label_valid, long_valid, task_valid, title_valid,
        within,
    },
    rows::originals_valid,
    *,
};

const MAX_CANDIDATES: u32 = 8;
const MAX_FILES: usize = 64;
const MAX_ADVICE: usize = 100;
const MAX_MARKS: usize = 200;
const MAX_EXAMPLES: usize = 8;
const NOTE_CHARS: usize = 4_000;
/// A list shows the start of a text. The item itself has it whole.
const EXCERPT_CHARS: usize = 2_048;
const TEXT_BYTES: usize = 256 * 1024;

row!(MediaItem, "media_item", |r, scope| {
    identity_valid(r, scope)
        && facts_valid(r)
        && advice_valid(r)
        && files_valid(r)
        && r.decision
            .as_ref()
            .is_none_or(|decision| decision_valid(decision, r))
});

fn identity_valid(item: &MediaItem, scope: &Scope) -> bool {
    scope.parent(&item.round_id)
        && revision(&item.revision)
        && optional_id(&item.target_id)
        && (!item.published || item.target_id.is_some())
        && title_valid(&item.title)
        && signed(&item.order)
        && disposition_valid(&item.disposition)
}

fn facts_valid(item: &MediaItem) -> bool {
    bounded_unique(item.metadata.iter().map(|fact| fact.field_id.as_str()), 20)
        && item.metadata.iter().all(|fact| value_valid(&fact.value))
        && item.group_path.len() <= 2
        && item.group_path.iter().all(|group| {
            id_valid(&group.field_id)
                && group.value.as_ref().is_none_or(value_valid)
                && decimal(&group.item_count)
        })
        && item
            .hint
            .as_deref()
            .is_none_or(|hint| within(hint, NOTE_CHARS))
        && task_valid(&item.task)
}

fn value_valid(value: &MediaValue) -> bool {
    match value {
        MediaValue::Text(text) => within(text, 65_536),
        MediaValue::Number(number) => number.is_finite(),
        MediaValue::Bool(_) => true,
    }
}

fn candidates(item: &MediaItem) -> u32 {
    item.review.candidates.unwrap_or(0)
}

fn place_valid(place: Option<u32>, item: &MediaItem) -> bool {
    place.is_none_or(|place| (1..=candidates(item)).contains(&place))
}

fn advice_valid(item: &MediaItem) -> bool {
    let review = &item.review;
    let mut advised = BTreeSet::new();
    candidates(item) <= MAX_CANDIDATES
        && review.round_title.as_deref().is_none_or(title_valid)
        && review
            .frame_rate
            .is_none_or(|rate| (1.0..=240.0).contains(&rate))
        && item.advice_count as usize <= MAX_ADVICE
        && (item.advice_count == 0) == review.suggestion.is_none()
        && review
            .suggestion
            .as_ref()
            .is_none_or(|advice| suggestion_valid(advice, item))
        && item
            .advised_candidates
            .iter()
            .all(|place| place_valid(Some(*place), item) && advised.insert(*place))
}

fn suggestion_valid(advice: &MediaSuggestion, item: &MediaItem) -> bool {
    let accepts = advice.disposition == "accepted";
    advice.id.as_deref().is_some_and(id_valid)
        && decided(&advice.disposition)
        && matches!(advice.source.as_str(), "agent" | "check")
        && within(&advice.note, NOTE_CHARS)
        && advice.author.as_deref().is_none_or(label_valid)
        && place_valid(advice.candidate, item)
        && (accepts || advice.candidate.is_none())
        && (!accepts || candidates(item) < 2 || advice.candidate.is_some())
}

fn files_valid(item: &MediaItem) -> bool {
    originals_valid(&item.originals)
        && item
            .originals
            .iter()
            .all(|file| place_valid(file.candidate, item) && title_valid(&file.filename))
        && item.missing.len() <= MAX_FILES
        && item.missing.iter().all(|file| {
            place_valid(file.candidate, item)
                && label_valid(&file.label)
                && matches!(file.reason.as_str(), "missing" | "unavailable")
        })
        && item.texts.len() <= MAX_FILES
        && item
            .texts
            .iter()
            .all(|text| place_valid(text.candidate, item) && text_valid(text))
}

fn text_valid(text: &MediaText) -> bool {
    label_valid(&text.label)
        && decimal(&text.size)
        && text.text.len() <= TEXT_BYTES
        && text
            .reference
            .as_ref()
            .is_none_or(|slot| slot.place > 0 && label_valid(&slot.label))
}

fn excerpts(texts: &[MediaText]) -> bool {
    texts.iter().all(|text| within(&text.text, EXCERPT_CHARS))
}

fn decision_valid(decision: &MediaDecision, item: &MediaItem) -> bool {
    decided(&decision.disposition)
        && within(&decision.note, NOTE_CHARS)
        && place_valid(decision.candidate, item)
        && (!decision.current || decision.disposition == item.disposition)
}

pub(super) fn items(body: &str, selected: &str) -> Decoded {
    decode::<MediaItemPage>(body, selected, PAGE_BYTES, |list, scope| {
        page_valid(&list.page, scope, |row| {
            row.valid(scope) && excerpts(&row.texts)
        }) && counts_valid(&list.counts)
            && marks_valid(&list.marks, &list.counts.total)
    })
}

/// The ribbon needs every item or none. A part would show a wrong place.
fn marks_valid(marks: &[MediaMark], total: &str) -> bool {
    bounded_unique(marks.iter().map(|mark| mark.id.as_str()), MAX_MARKS)
        && marks
            .iter()
            .all(|mark| title_valid(&mark.title) && disposition_valid(&mark.disposition))
        && (marks.is_empty() || decimal_u64(total) == Some(marks.len() as u64))
}

pub(super) fn item(body: &str, selected: &str) -> Decoded {
    decode_detail::<MediaItemDetail>(body, selected, |detail, scope| {
        let item = &detail.summary;
        item.valid(scope)
            && scope.object_id.as_ref() == Some(&item.id)
            && bounded_unique(detail.advice.iter().map(|row| row.id.as_str()), MAX_ADVICE)
            && detail.advice.iter().all(|row| {
                matches!(row.state.as_str(), "current" | "dismissed" | "outdated")
                    && past_or_current(row, item)
            })
            && newest_first(&detail.advice)
            && current_agrees(detail)
            && detail.follow_up.as_ref().is_none_or(follow_up_valid)
    })
}

/// An outdated suggestion can name a candidate that the item no longer has.
fn past_or_current(row: &MediaAdvice, item: &MediaItem) -> bool {
    if row.state == "current" {
        return suggestion_valid(&row.suggestion, item);
    }
    decided(&row.suggestion.disposition)
        && within(&row.suggestion.note, NOTE_CHARS)
        && row.suggestion.author.as_deref().is_none_or(label_valid)
        && row
            .suggestion
            .candidate
            .is_none_or(|place| (1..=MAX_CANDIDATES).contains(&place))
}

/// Compares to the second, because the parts of a second can have any number of digits.
fn newest_first(advice: &[MediaAdvice]) -> bool {
    fn second(row: &MediaAdvice) -> Option<&str> {
        row.created_at.get(..19)
    }
    advice.iter().all(|row| second(row).is_some())
        && advice
            .windows(2)
            .all(|pair| second(&pair[0]) >= second(&pair[1]))
}

/// The list and the item must say the same about what an agent advises now.
fn current_agrees(detail: &MediaItemDetail) -> bool {
    let mut current = detail.advice.iter().filter(|row| row.state == "current");
    let newest = current.next();
    let count = usize::from(newest.is_some()) + current.count();
    let shown = detail.summary.review.suggestion.as_ref();
    count == detail.summary.advice_count as usize
        && newest.map(|row| row.id.as_str()) == shown.and_then(|advice| advice.id.as_deref())
}

fn follow_up_valid(follow_up: &MediaFollowUp) -> bool {
    matches!(follow_up.kind.as_str(), "ticket" | "worker_reason")
        && task_valid(&follow_up.task)
        && follow_up.reason.as_deref().is_none_or(long_valid)
}

row!(MediaExample, "media_example", |r, scope| {
    !scope.parent(&r.round_id)
        && [&r.round_id, &r.item_id, &r.target_id]
            .into_iter()
            .all(|id| id_valid(id))
        && [&r.title, &r.round_title, &r.source_name]
            .into_iter()
            .all(|text| title_valid(text))
        && !(r.originals.is_empty() && r.texts.is_empty())
        && originals_valid(&r.originals)
        && r.texts.len() <= MAX_FILES
        && r.texts.iter().all(text_valid)
        && excerpts(&r.texts)
});

/// The cursor counts the places that were checked. So a page can be short or empty and still lead on.
pub(super) fn examples(body: &str, selected: &str) -> Decoded {
    decode::<Page<MediaExample>>(body, selected, PAGE_BYTES, |page, scope| {
        page.schema_version == 1
            && scope.object_id.is_some()
            && page.project_id == scope.project_id
            && page.parent_id == scope.parent_id
            && match &page.next_cursor {
                Some(cursor) => page.has_more && cursor_valid(cursor),
                None => !page.has_more,
            }
            && unique(page.rows.iter().map(Row::key), MAX_EXAMPLES)
            && page.rows.iter().all(|row| row.valid(scope))
    })
}
