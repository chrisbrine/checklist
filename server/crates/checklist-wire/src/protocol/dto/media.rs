use super::*;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum MediaValue {
    Text(String),
    Number(f64),
    Bool(bool),
}

record!(MediaType {
    id: String,
    project_id: String,
    revision: String,
    title: String,
    state: String,
    enabled: bool,
});

record!(MediaRound {
    id: String,
    project_id: String,
    revision: String,
    type_id: String,
    type_title: String,
    type_retired: bool,
    title: String,
    state: String,
    item_count: String,
    waiting_count: String,
    task: Option<MediaTask>,
    created_at: String,
});

record!(MediaTask {
    id: String,
    key: Option<String>,
    title: Option<String>,
    status_name: Option<String>,
});

record!(MediaRoundDetail {
    summary: MediaRound,
    layout: MediaLayout,
    fields: Vec<MediaField>,
    slots: Vec<MediaSlot>,
    rubric: String,
    direction_count: String,
    directions: Vec<MediaDirection>,
    more_directions: Option<String>,
    context_changed: bool,
    cancel_reason: Option<String>,
    predecessor_round_id: Option<String>,
    result: MediaResult,
});

record!(MediaResult {
    sent_at: Option<String>,
    ticket_count: String,
    tickets: Vec<MediaTask>,
    more_tickets: Option<String>,
    unsent: String,
    without_ticket: String,
});

record!(MediaLayout {
    kind: String,
    loops: bool,
    review_in_draft: bool,
    frame_rate: Option<f64>,
    frame_rate_field_id: Option<String>,
    primary_slot_id: Option<String>,
    reference_slot_ids: Vec<String>,
});

record!(MediaField {
    id: String,
    label: String,
    kind: String,
    choices: Vec<String>,
});

record!(MediaSlot {
    id: String,
    label: String,
    kind: String,
});

record!(MediaDirection {
    id: String,
    kind: String,
    text: String,
    truncated: bool,
    created_at: String,
});

#[derive(Deserialize, Serialize)]
pub struct MediaItemPage {
    #[serde(flatten)]
    pub page: Page<MediaItem>,
    pub counts: MediaCounts,
    pub marks: Vec<MediaMark>,
}

record!(MediaCounts {
    total: String,
    shown: String,
    pending: String,
    accepted: String,
    changes_requested: String,
    needs_look: String,
    stale: String,
    excluded: String,
});

record!(MediaCountsDetail {
    project_id: String,
    round_id: String,
    counts: MediaCounts,
    item: Option<MediaItemShown>,
});

record!(MediaItemShown {
    id: String,
    shown: bool,
});

record!(MediaMark {
    id: String,
    title: String,
    disposition: String,
});

record!(MediaItem {
    id: String,
    project_id: String,
    round_id: String,
    revision: String,
    target_id: Option<String>,
    title: String,
    order: String,
    disposition: String,
    published: bool,
    ready: bool,
    metadata: Vec<MediaFact>,
    group_path: Vec<MediaGroup>,
    hint: Option<String>,
    task: Option<MediaTask>,
    review: MediaReview,
    advice_count: u32,
    advised_candidates: Vec<u32>,
    originals: Vec<MediaOriginal>,
    missing: Vec<MediaMissing>,
    texts: Vec<MediaText>,
    decision: Option<MediaDecision>,
});

record!(MediaFact {
    field_id: String,
    value: MediaValue,
});

record!(MediaGroup {
    field_id: String,
    value: Option<MediaValue>,
    item_count: String,
});

record!(MediaMissing {
    candidate: Option<u32>,
    label: String,
    take: Option<bool>,
    reason: String,
});

record!(MediaText {
    candidate: Option<u32>,
    reference: Option<MediaReference>,
    label: String,
    text: String,
    truncated: bool,
    size: String,
});

record!(MediaDecision {
    disposition: String,
    note: String,
    candidate: Option<u32>,
    decided_at: String,
    current: bool,
});

record!(MediaItemDetail {
    summary: MediaItem,
    advice: Vec<MediaAdvice>,
    follow_up: Option<MediaFollowUp>,
});

record!(MediaAdvice {
    id: String,
    suggestion: MediaSuggestion,
    created_at: String,
    state: String,
});

record!(MediaFollowUp {
    kind: String,
    task: Option<MediaTask>,
    reason: Option<String>,
});

record!(MediaExample {
    id: String,
    project_id: String,
    round_id: String,
    item_id: String,
    target_id: String,
    title: String,
    round_title: String,
    source_name: String,
    decided_at: String,
    originals: Vec<MediaOriginal>,
    texts: Vec<MediaText>,
});
