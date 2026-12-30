mod filter;

use super::{MAX_ROWS, MediaView, ReadKind, TARGET_BYTES, View, id_valid, workspace_query};
use crate::browser_selector;
use filter::{CachedFilter, filter, match_fields, media_filter, parse_cached};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug)]
pub struct QueryError;

#[derive(Default)]
pub struct ReadQuery {
    params: BTreeMap<String, String>,
    cached: Option<CachedFilter>,
}

impl Serialize for ReadQuery {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.params.serialize(serializer)
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketFilter {
    pub view: View,
}

impl ReadQuery {
    pub fn parse(kind: ReadKind, raw: Option<&str>) -> Result<Self, QueryError> {
        let mut query = Self::default();
        if let Some(raw) = raw {
            query.parse_pairs(kind, raw)?;
        }
        query.cross_check(kind)?;
        Ok(query)
    }

    fn parse_pairs(&mut self, kind: ReadKind, raw: &str) -> Result<(), QueryError> {
        if raw.len() > TARGET_BYTES {
            return Err(QueryError);
        }
        for pair in raw.split('&') {
            self.insert(kind, pair)?;
        }
        Ok(())
    }

    fn insert(&mut self, kind: ReadKind, pair: &str) -> Result<(), QueryError> {
        let (key, value) = pair.split_once('=').ok_or(QueryError)?;
        let value = decode_component(value, true)?;
        let parsed_filter = parse_cached(kind, key, &value)?;
        if parsed_filter.is_none() && !accepted(kind, key, &value) {
            return Err(QueryError);
        }
        if self.params.insert(key.to_owned(), value).is_some() {
            return Err(QueryError);
        }
        if let Some(parsed) = parsed_filter {
            self.cached = Some(parsed);
        }
        Ok(())
    }

    fn cross_check(&self, kind: ReadKind) -> Result<(), QueryError> {
        use ReadKind::*;
        let invalid = match kind {
            History => self.has("task_id") == self.has("triage_id"),
            NeedsYou => self.get("surface") != Some("requests"),
            RequestFiles => !self.has("kind"),
            RequestRecipients => !self.has("answer"),
            Received => self.received_invalid(),
            Tickets => self.has("ids") && self.has("cursor"),
            MediaRoundHeader => self.has("directions") && self.has("tickets"),
            other => workspace_query::cross_check(other, self),
        };
        if invalid { Err(QueryError) } else { Ok(()) }
    }

    fn received_invalid(&self) -> bool {
        !self.has("project_id")
            || (self.has("message_id") && (self.has("limit") || self.has("cursor")))
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.params.get(key).map(String::as_str)
    }

    pub fn has(&self, key: &str) -> bool {
        self.params.contains_key(key)
    }

    pub fn limit(&self, default: usize) -> usize {
        self.get("limit")
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    }

    pub fn pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.params
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
    }

    pub fn ticket_filter(&self) -> Option<TicketFilter> {
        match &self.cached {
            Some(CachedFilter::Ticket(parsed)) => Some(parsed.clone()),
            _ => self.get("filter").and_then(filter),
        }
    }

    pub fn media_filter(&self) -> Option<MediaView> {
        match &self.cached {
            Some(CachedFilter::Media(parsed)) => Some(parsed.clone()),
            _ => self.get("filter").and_then(media_filter),
        }
    }

    pub fn match_fields(&self) -> Option<Vec<String>> {
        match &self.cached {
            Some(CachedFilter::MatchFields(parsed)) => Some(parsed.clone()),
            _ => self.get("match").and_then(match_fields),
        }
    }

    pub fn ticket_ids(&self) -> Option<Vec<&str>> {
        self.get("ids").map(|raw| raw.split(',').collect())
    }

    pub fn skip_facets(&self) -> bool {
        self.get("facets") == Some("none")
    }

    pub fn without_cursor(&self) -> Self {
        let mut params = self.params.clone();
        params.remove("cursor");
        params.remove("directions");
        params.remove("tickets");
        params.remove("members");
        params.remove("facets");
        Self {
            params,
            cached: self.cached.clone(),
        }
    }
}

fn accepted(kind: ReadKind, key: &str, value: &str) -> bool {
    use ReadKind::*;
    match (kind, key) {
        (_, "cursor") => (matches!(kind, Events | Projects) || kind.paged()) && cursor_valid(value),
        (_, "limit") => kind.paged() && limit_valid(kind, value),
        _ => selector(kind, key, value),
    }
}

fn limit_valid(kind: ReadKind, value: &str) -> bool {
    value
        .parse::<usize>()
        .is_ok_and(|n| (1..=kind.max_rows()).contains(&n) && n.to_string() == value)
}

fn selector(kind: ReadKind, key: &str, value: &str) -> bool {
    use ReadKind::*;
    match (kind, key) {
        (
            Tickets | NeedsYou | Triages | Epics | WorkspaceActivity | WorkspaceOverviewSummary,
            "text",
        ) => value.len() <= 4000 && !value.contains('\0'),
        (Tickets, "filter") => filter(value).is_some(),
        (Tickets, "ids") => ids_valid(value),
        (Tickets, "facets") => value == "none",
        (Projects, "state") => value == "archived",
        (Project | Attachments, "more") => value == "1",
        (
            NeedsYou
            | Roster
            | Agents
            | Received
            | WorkspaceActivity
            | WorkspaceOverview
            | WorkspaceOverviewSummary,
            "project_id",
        ) => browser_selector::valid(value),
        (Roster, "include_quiet") | (Agents, "include_ended") | (Epics, "archived") => {
            matches!(value, "true" | "false")
        }
        (Agents, "machine_id")
        | (Triages | History, "triage_id")
        | (Epics, "epic_id")
        | (History, "task_id")
        | (Received, "message_id") => id_valid(value),
        _ => ticket_selector(kind, key, value),
    }
}

fn ticket_selector(kind: ReadKind, key: &str, value: &str) -> bool {
    use ReadKind::*;
    match (kind, key) {
        (Triages, "state") => matches!(value, "current" | "past" | "all"),
        (TriageStays, "state") => matches!(value, "current" | "past"),
        (BatchDetail, "members") => cursor_valid(value),
        (History, "kind") => matches!(value, "event" | "message"),
        _ => request_selector(kind, key, value),
    }
}

fn request_selector(kind: ReadKind, key: &str, value: &str) -> bool {
    use ReadKind::*;
    match (kind, key) {
        (NeedsYou, "surface") => value == "requests",
        (Request, "more") => value == "1",
        (RequestFiles, "kind") => {
            matches!(value, "submitted" | "earlier_request" | "earlier_review")
        }
        (RequestRecipients, "answer") => id_valid(value),
        (NeedsYou, "owner_inbox_kind") => value == "media",
        (NeedsYou, "owner_inbox_status") => {
            matches!(value, "all" | "open" | "snoozed" | "answered")
        }
        _ => workspace_query::selector(kind, key, value) || media_selector(kind, key, value),
    }
}

fn media_selector(kind: ReadKind, key: &str, value: &str) -> bool {
    use ReadKind::*;
    match (kind, key) {
        (MediaItems | MediaItemCounts, "filter") => media_filter(value).is_some(),
        (MediaExamples, "match") => match_fields(value).is_some(),
        (MediaRounds, "state") => matches!(
            value,
            "live" | "earlier" | "draft" | "open" | "closed" | "canceled" | "archived"
        ),
        (MediaRoundHeader, "directions" | "tickets") => cursor_valid(value),
        (MediaRounds, "type_id") | (MediaItemCounts, "item_id") => id_valid(value),
        _ => false,
    }
}

pub fn cursor_valid(value: &str) -> bool {
    (1..=4096).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn ids_valid(value: &str) -> bool {
    if value.is_empty() || value.len() > TARGET_BYTES {
        return false;
    }
    let mut seen = std::collections::BTreeSet::new();
    for id in value.split(',') {
        if !id_valid(id) || seen.len() >= MAX_ROWS || !seen.insert(id) {
            return false;
        }
    }
    !seen.is_empty()
}

pub fn strong_etag(value: &str) -> bool {
    value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .is_some_and(|tag| {
            tag.bytes()
                .all(|byte| byte == b'!' || (b'#'..=b'~').contains(&byte))
        })
}

pub(super) fn decode_component(value: &str, form: bool) -> Result<String, QueryError> {
    let mut input = value.bytes();
    let mut output = Vec::with_capacity(value.len());
    while let Some(byte) = input.next() {
        output.push(match byte {
            b'+' if form => b' ',
            b'%' => {
                let high = input.next().and_then(hex).ok_or(QueryError)?;
                let low = input.next().and_then(hex).ok_or(QueryError)?;
                high * 16 + low
            }
            _ => byte,
        });
    }
    String::from_utf8(output).map_err(|_| QueryError)
}

fn hex(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|digit| digit as u8)
}
