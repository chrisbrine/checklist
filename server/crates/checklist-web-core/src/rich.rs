use crate::protocol::{
    MAX_PROJECTS, MAX_ROWS, PAGE_BYTES, SMALL_PAGE_BYTES, cursor_valid, dto::*, id_valid,
};
use checklist_domain::json_input;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};

mod detail;
#[cfg(test)]
mod integration_tests;
mod integrations;
#[cfg(test)]
mod request_tests;
mod requests;
mod state;
// Its `row!` serves the modules below it.
#[macro_use]
mod rows;
mod media;
mod media_items;
mod tickets;

#[cfg(test)]
mod media_tests;
#[cfg(test)]
mod tests;

#[cfg(target_arch = "wasm32")]
type DecodeError = wasm_bindgen::JsError;
#[cfg(not(target_arch = "wasm32"))]
type DecodeError = &'static str;

type Decoded = Result<String, DecodeError>;
const INVALID: &str = "Invalid or out-of-scope Checklist projection";
/// The selected scope names up to `MAX_PROJECTS` projects with IDs of up to
/// 512 bytes, so it may need as much room as one page (CL-592).
const SCOPE_BYTES: usize = PAGE_BYTES;

fn error() -> DecodeError {
    #[cfg(target_arch = "wasm32")]
    return DecodeError::new(INVALID);
    #[cfg(not(target_arch = "wasm32"))]
    INVALID
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    #[serde(default)]
    allowed_projects: Vec<String>,
    project_id: Option<String>,
    parent_id: Option<String>,
    machine_id: Option<String>,
    /// The item of a read that names a round and an item.
    object_id: Option<String>,
    /// The list of a round header that this reply continues: `directions` or `tickets`.
    part: Option<String>,
    kind: Option<String>,
    answer_id: Option<String>,
}

impl Scope {
    fn valid(&self) -> bool {
        bounded_unique(
            self.allowed_projects.iter().map(String::as_str),
            MAX_PROJECTS,
        ) && optional_id(&self.project_id)
            && optional_id(&self.parent_id)
            && optional_id(&self.machine_id)
            && optional_id(&self.object_id)
            && matches!(self.part.as_deref(), None | Some("directions" | "tickets"))
            && (self.allowed_projects.is_empty()
                || self
                    .project_id
                    .as_ref()
                    .is_none_or(|p| self.allowed_projects.contains(p)))
    }

    fn includes(&self, project: &str) -> bool {
        id_valid(project)
            && match &self.project_id {
                Some(selected) => selected == project,
                None => self.allowed_projects.iter().any(|id| id == project),
            }
    }

    fn parent(&self, id: &str) -> bool {
        id_valid(id) && self.parent_id.as_deref() == Some(id)
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

fn decode<T: DeserializeOwned + Serialize>(
    body: &str,
    selected: &str,
    cap: usize,
    validate: impl FnOnce(&T, &Scope) -> bool,
) -> Decoded {
    if body.len() > cap || selected.len() > SCOPE_BYTES {
        return Err(error());
    }
    let scope: Scope = json_input::decode(selected.as_bytes()).map_err(|_| error())?;
    let result: Envelope<T> = json_input::decode(body.as_bytes()).map_err(|_| error())?;
    if !scope.valid() || !validate(&result.data, &scope) {
        return Err(error());
    }
    serde_json::to_string(&result.data).map_err(|_| error())
}

fn page<T: DeserializeOwned + Serialize + Row>(body: &str, selected: &str, cap: usize) -> Decoded {
    decode::<Page<T>>(body, selected, cap, |page, scope| {
        page_valid(page, scope, |row| row.valid(scope))
    })
}

fn page_valid<T: Row>(page: &Page<T>, scope: &Scope, validate: impl Fn(&T) -> bool) -> bool {
    page.schema_version == 1
        && page.project_id == scope.project_id
        && page.parent_id == scope.parent_id
        && pagination(page.rows.len(), page.has_more, &page.next_cursor)
        && unique(page.rows.iter().map(Row::key), MAX_ROWS)
        && page.rows.iter().all(validate)
}

fn pagination(rows: usize, more: bool, next: &Option<String>) -> bool {
    rows <= MAX_ROWS
        && match (more, next) {
            (true, Some(cursor)) => rows > 0 && cursor_valid(cursor),
            (false, None) => true,
            _ => false,
        }
}

trait Row {
    fn key(&self) -> (&str, &str, &str);
    fn valid(&self, scope: &Scope) -> bool;
}

fn unique<T: Ord>(items: impl Iterator<Item = T>, max: usize) -> bool {
    let mut seen = BTreeSet::new();
    items
        .take(max + 1)
        .all(|item| seen.len() < max && seen.insert(item))
}

fn bounded_unique<'a>(ids: impl Iterator<Item = &'a str>, max: usize) -> bool {
    let mut seen = BTreeSet::new();
    ids.take(max + 1)
        .all(|id| seen.len() < max && id_valid(id) && seen.insert(id))
}

fn decimal(value: &str) -> bool {
    value.parse::<u64>().is_ok_and(|v| value == v.to_string())
}

fn signed(value: &str) -> bool {
    value.parse::<i64>().is_ok_and(|v| value == v.to_string())
}

fn revision(value: &str) -> bool {
    signed(value) && !value.starts_with('-') && value != "0"
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn optional_id(id: &Option<String>) -> bool {
    id.as_deref().is_none_or(id_valid)
}

macro_rules! export {
    ($name:ident, $js:ident, $implementation:expr) => {
        #[cfg_attr(target_arch = "wasm32", wasm_bindgen::prelude::wasm_bindgen(js_name = $js))]
        pub fn $name(response: &str, scope: &str) -> Decoded {
            ($implementation)(response, scope)
        }
    };
}

export!(decode_all_tickets, decodeAllTickets, |body, scope| {
    tickets::decode_page(body, scope, false)
});
export!(decode_rich_tickets, decodeRichTickets, |body, scope| {
    tickets::decode_page(body, scope, true)
});
export!(decode_triages, decodeTriages, tickets::triages);
export!(decode_epics, decodeEpics, |body, scope| page::<Epic>(
    body, scope, PAGE_BYTES
));
export!(decode_project_detail, decodeProjectDetail, detail::project);
export!(decode_policy, decodePolicy, detail::policy);
export!(decode_taxonomy, decodeTaxonomy, detail::taxonomy);
export!(decode_ticket_detail, decodeTicketDetail, detail::ticket);
export!(
    decode_ticket_attempts,
    decodeTicketAttempts,
    |body, scope| page::<Attempt>(body, scope, PAGE_BYTES)
);
export!(decode_ticket_review, decodeTicketReview, tickets::review);
export!(
    decode_ticket_relations,
    decodeTicketRelations,
    |body, scope| page::<Relation>(body, scope, PAGE_BYTES)
);
export!(
    decode_ticket_attachments,
    decodeTicketAttachments,
    |body, scope| page::<Attachment>(body, scope, PAGE_BYTES)
);
export!(decode_ticket_history, decodeTicketHistory, |body, scope| {
    page::<History>(body, scope, PAGE_BYTES)
});
export!(decode_needs_you, decodeNeedsYou, detail::needs_you);
export!(decode_request_detail, decodeRequestDetail, detail::request);
export!(
    decode_request_answers,
    decodeRequestAnswers,
    requests::answers
);
export!(decode_request_files, decodeRequestFiles, requests::files);
export!(
    decode_request_recipients,
    decodeRequestRecipients,
    requests::recipients
);
export!(request_state, requestState, state::compute);
export!(
    decode_agents_roster,
    decodeAgentsRoster,
    |body, scope| page::<Computer>(body, scope, SMALL_PAGE_BYTES)
);
export!(decode_agents, decodeAgents, |body, scope| page::<Agent>(
    body,
    scope,
    SMALL_PAGE_BYTES
));
export!(decode_agent_received, decodeAgentReceived, |body, scope| {
    page::<Received>(body, scope, SMALL_PAGE_BYTES)
});

export!(decode_media_types, decodeMediaTypes, media::types);
export!(decode_media_rounds, decodeMediaRounds, media::rounds);
export!(decode_media_round, decodeMediaRound, media::round);
export!(decode_media_counts, decodeMediaCounts, media::counts);
export!(decode_media_items, decodeMediaItems, media_items::items);
export!(decode_media_item, decodeMediaItem, media_items::item);
export!(
    decode_media_examples,
    decodeMediaExamples,
    media_items::examples
);
export!(decode_change, decodeChange, read_change);

fn read_change(payload: &str, selected: &str) -> Decoded {
    if payload.len() > 4096 || selected.len() > SCOPE_BYTES {
        return Err(error());
    }
    let scope: Scope = json_input::decode(selected.as_bytes()).map_err(|_| error())?;
    let change: Change = json_input::decode(payload.as_bytes()).map_err(|_| error())?;
    if !scope.valid()
        || !change.valid()
        || (!change.is_installation_integration() && !scope.includes(&change.project_id))
    {
        return Err(error());
    }
    serde_json::to_string(&change).map_err(|_| error())
}
