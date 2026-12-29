use crate::protocol::{
    AllowedProjects, MAX_ROWS, PAGE_BYTES, SMALL_PAGE_BYTES, bounded_unique, cursor_valid,
    decimal_u64, digest_valid as digest, dto::*, id_valid, optional_id,
    pagination_valid as pagination, revision_valid as revision, scope_includes,
    scope_projects_valid, unique_items as unique,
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
mod scope;
mod ticket_decoders;
mod ticket_records;
mod tickets;

#[cfg(test)]
mod media_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod ticket_bounds_tests;
#[cfg(test)]
mod ticket_replies_tests;

use scope::{Scope, read_change};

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
struct Envelope<T> {
    data: T,
}

fn parse_scope(selected: &str) -> Result<Scope, DecodeError> {
    if selected.len() > SCOPE_BYTES {
        return Err(error());
    }
    let scope: Scope = json_input::decode(selected.as_bytes()).map_err(|_| error())?;
    scope.valid().then_some(scope).ok_or_else(error)
}

fn decode<T: DeserializeOwned + Serialize>(
    body: &str,
    selected: &str,
    cap: usize,
    validate: impl FnOnce(&T, &Scope) -> bool,
) -> Decoded {
    let scope = parse_scope(selected)?;
    decode_with_scope(body, &scope, cap, validate)
}

fn decode_with_scope<T: DeserializeOwned + Serialize>(
    body: &str,
    scope: &Scope,
    cap: usize,
    validate: impl FnOnce(&T, &Scope) -> bool,
) -> Decoded {
    if body.len() > cap {
        return Err(error());
    }
    let result: Envelope<T> = json_input::decode(body.as_bytes()).map_err(|_| error())?;
    if !validate(&result.data, scope) {
        return Err(error());
    }
    serde_json::to_string(&result.data).map_err(|_| error())
}

fn page<T: DeserializeOwned + Serialize + Row>(body: &str, selected: &str, cap: usize) -> Decoded {
    let scope = parse_scope(selected)?;
    page_with_scope::<T>(body, &scope, cap)
}

fn page_with_scope<T: DeserializeOwned + Serialize + Row>(
    body: &str,
    scope: &Scope,
    cap: usize,
) -> Decoded {
    decode_with_scope::<Page<T>>(body, scope, cap, |page, scope| {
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

trait Row {
    fn key(&self) -> (&str, &str, &str);
    fn valid(&self, scope: &Scope) -> bool;
}

fn decimal(value: &str) -> bool {
    decimal_u64(value).is_some()
}

fn signed(value: &str) -> bool {
    let (negative, digits) = match value.strip_prefix('-') {
        Some(rest) => (true, rest.as_bytes()),
        None => (false, value.as_bytes()),
    };
    let canonical = !digits.is_empty()
        && digits.iter().all(u8::is_ascii_digit)
        && if negative {
            digits[0] != b'0'
        } else {
            digits.len() == 1 || digits[0] != b'0'
        };
    canonical && value.parse::<i64>().is_ok()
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
export!(
    decode_triage_stays,
    decodeTriageStays,
    ticket_decoders::triage_stays
);
export!(
    decode_triage_batches,
    decodeTriageBatches,
    ticket_decoders::triage_batches
);
export!(
    decode_batch_detail,
    decodeBatchDetail,
    ticket_decoders::batch_detail
);
export!(
    decode_ticket_requests,
    decodeTicketRequests,
    ticket_decoders::ticket_requests
);
export!(
    decode_ticket_health,
    decodeTicketHealth,
    ticket_decoders::ticket_health
);
export!(
    decode_earlier_files,
    decodeEarlierFiles,
    ticket_decoders::earlier_files
);
export!(
    decode_ticket_sources,
    decodeTicketSources,
    ticket_decoders::ticket_sources
);
export!(
    decode_submissions,
    decodeSubmissions,
    ticket_decoders::submissions
);
export!(
    decode_submission_detail,
    decodeSubmissionDetail,
    ticket_decoders::submission_detail
);
export!(
    decode_note_detail,
    decodeNoteDetail,
    ticket_decoders::note_detail
);
export!(
    decode_note_deliveries,
    decodeNoteDeliveries,
    ticket_decoders::note_deliveries
);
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
