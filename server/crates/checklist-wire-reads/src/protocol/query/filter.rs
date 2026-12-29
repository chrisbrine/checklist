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

pub(super) fn base64url(value: &str) -> Option<Vec<u8>> {
    if value.len() % 4 == 1 || value.is_empty() {
        return None;
    }
    let mut output = Vec::with_capacity(value.len() * 3 / 4);
    let (mut pending, mut bits) = (0u16, 0);
    for byte in value.bytes() {
        pending = (pending << 6) | u16::from(sextet(byte)?);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((pending >> bits) as u8);
            pending &= (1 << bits) - 1;
        }
    }
    (pending == 0).then_some(output)
}

pub(super) fn sextet(byte: u8) -> Option<u8> {
    Some(match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'-' => 62,
        b'_' => 63,
        _ => return None,
    })
}
