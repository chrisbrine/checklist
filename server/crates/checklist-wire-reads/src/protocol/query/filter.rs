use super::{
    super::media_view::{parse_match_fields, parse_media_filter},
    MediaView, QueryError, ReadKind, TicketFilter,
};
use crate::json_input;

#[derive(Clone)]
pub(super) enum CachedFilter {
    Ticket(TicketFilter),
    Media(MediaView),
    MatchFields(Vec<String>),
}

pub(super) fn parse_cached(
    kind: ReadKind,
    key: &str,
    value: &str,
) -> Result<Option<CachedFilter>, QueryError> {
    use ReadKind::*;
    match (kind, key) {
        (Tickets, "filter") => filter(value)
            .map(|f| Some(CachedFilter::Ticket(f)))
            .ok_or(QueryError),
        (MediaItems | MediaItemCounts, "filter") => media_filter(value)
            .map(|f| Some(CachedFilter::Media(f)))
            .ok_or(QueryError),
        (MediaExamples, "match") => match_fields(value)
            .map(|f| Some(CachedFilter::MatchFields(f)))
            .ok_or(QueryError),
        _ => Ok(None),
    }
}

pub(super) fn filter(value: &str) -> Option<TicketFilter> {
    let bytes = base64url(value)?;
    let parsed: TicketFilter = json_input::decode(&bytes).ok()?;
    (matches!(
        parsed.view.surface.as_str(),
        "tickets" | "archived" | "trash"
    ) && parsed.view.valid())
    .then_some(parsed)
}

pub(super) fn media_filter(value: &str) -> Option<MediaView> {
    parse_media_filter(&base64url(value)?)
}

pub(super) fn match_fields(value: &str) -> Option<Vec<String>> {
    parse_match_fields(&base64url(value)?)
}

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

pub(super) fn base64url(value: &str) -> Option<Vec<u8>> {
    (!value.is_empty())
        .then(|| URL_SAFE_NO_PAD.decode(value).ok())
        .flatten()
}
