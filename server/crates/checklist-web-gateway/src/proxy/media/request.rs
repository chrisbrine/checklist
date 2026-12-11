use super::PREFIX;
use crate::{admission, browser_protocol::path_id};
use axum::http::{HeaderMap, Method, StatusCode, header, request::Parts};
use checklist_domain::{
    browser_media::{MAX_RANGE, Representation, Selector, sha256_valid},
    browser_selector,
};
use uuid::Uuid;

const FORBIDDEN: StatusCode = StatusCode::FORBIDDEN;
const BAD_REQUEST: StatusCode = StatusCode::BAD_REQUEST;
const BAD_RANGE: StatusCode = StatusCode::RANGE_NOT_SATISFIABLE;

pub(super) struct MediaRequest {
    pub selector: Selector,
    pub download: bool,
    pub destination: Destination,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Destination {
    Image,
    Video,
    Audio,
    Empty,
    Document,
}

impl MediaRequest {
    pub(super) fn parse(parts: &Parts) -> Result<Self, StatusCode> {
        if parts.method != Method::GET {
            return Err(FORBIDDEN);
        }
        let path = parts
            .uri
            .path()
            .strip_prefix(PREFIX)
            .ok_or(StatusCode::NOT_FOUND)?;
        let (project, suffix) = path.split_once('/').ok_or(StatusCode::NOT_FOUND)?;
        if !browser_selector::valid(project) {
            return Err(BAD_REQUEST);
        }
        let input = parse_query(parts.uri.query().unwrap_or_default())?;
        let destination = destination(&parts.headers, input.download)?;
        let selector = input.selector(project, suffix)?;
        Ok(Self {
            selector,
            download: input.download,
            destination,
        })
    }
}

fn destination(headers: &HeaderMap, download: bool) -> Result<Destination, StatusCode> {
    let mode = admission::singleton(headers, "sec-fetch-mode")?;
    let dest = admission::singleton(headers, "sec-fetch-dest")?;
    match (mode, dest) {
        (Some("navigate"), Some("document")) if download => Ok(Destination::Document),
        (Some("cors" | "no-cors" | "same-origin"), Some("image")) => Ok(Destination::Image),
        (Some("cors" | "no-cors" | "same-origin"), Some("video")) => Ok(Destination::Video),
        (Some("cors" | "no-cors" | "same-origin"), Some("audio")) => Ok(Destination::Audio),
        (Some("cors" | "same-origin"), Some("empty")) => Ok(Destination::Empty),
        _ => Err(FORBIDDEN),
    }
}

struct Query<'a> {
    version: i64,
    sha256: &'a str,
    download: bool,
}

impl<'a> Query<'a> {
    fn selector(&self, project: &str, suffix: &str) -> Result<Selector, StatusCode> {
        let project_id = project.to_owned();
        let object_version = self.version;
        let sha256 = self.sha256.to_owned();
        let parts: Vec<_> = suffix.split('/').collect();
        let id = |raw| path_id(raw).ok_or(BAD_REQUEST);
        let selector = match parts.as_slice() {
            ["tickets", ticket, "attachments", attachment, representation] => attachment_selector(
                (project_id, object_version, sha256),
                (ticket, attachment, representation),
            )?,
            ["media", round, item, target, reference] => Selector::MediaOriginal {
                project_id,
                object_version,
                sha256,
                round_id: id(round)?,
                item_id: id(item)?,
                target_id: id(target)?,
                reference_id: uuid(reference)?,
            },
            ["icon", object] if !self.download => Selector::ProjectIcon {
                project_id,
                object_version,
                sha256,
                object_id: uuid(object)?,
            },
            _ => return Err(StatusCode::NOT_FOUND),
        };
        Ok(selector)
    }
}

fn parse_query(query: &str) -> Result<Query<'_>, StatusCode> {
    let mut fields = [None; 3];
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').ok_or(BAD_REQUEST)?;
        let field = match key {
            "object_version" => &mut fields[0],
            "sha256" => &mut fields[1],
            "download" => &mut fields[2],
            _ => return Err(BAD_REQUEST),
        };
        if field.replace(value).is_some() {
            return Err(BAD_REQUEST);
        }
    }
    let [Some(version), Some(sha256), download] = fields else {
        return Err(BAD_REQUEST);
    };
    parse_query_values(version, sha256, download)
}

fn parse_query_values<'a>(
    version: &str,
    sha256: &'a str,
    download: Option<&str>,
) -> Result<Query<'a>, StatusCode> {
    let version = version
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == version)
        .ok_or(BAD_REQUEST)?;
    if !sha256_valid(sha256) || !matches!(download, None | Some("1")) {
        return Err(BAD_REQUEST);
    }
    Ok(Query {
        version,
        sha256,
        download: download.is_some(),
    })
}

fn attachment_selector(
    (project_id, object_version, sha256): (String, i64, String),
    (ticket, attachment, representation): (&str, &str, &str),
) -> Result<Selector, StatusCode> {
    let representation = match representation {
        "preview" => Representation::Preview,
        "original" => Representation::Original,
        _ => return Err(StatusCode::NOT_FOUND),
    };
    Ok(Selector::Attachment {
        project_id,
        object_version,
        sha256,
        representation,
        ticket_id: path_id(ticket).ok_or(BAD_REQUEST)?,
        attachment_id: path_id(attachment).ok_or(BAD_REQUEST)?,
    })
}

fn uuid(text: &str) -> Result<String, StatusCode> {
    Uuid::parse_str(text)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == text)
        .map(|id| id.to_string())
        .ok_or(BAD_REQUEST)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Range {
    pub start: u64,
    pub end: u64,
}

impl Range {
    pub(super) fn parse(headers: &HeaderMap, size: u64) -> Result<Option<Self>, StatusCode> {
        let value = admission::singleton(headers, "range").map_err(|_| BAD_RANGE)?;
        value.map(|text| Self::normalized(text, size)).transpose()
    }

    fn normalized(text: &str, size: u64) -> Result<Self, StatusCode> {
        let (start, end) = text
            .strip_prefix("bytes=")
            .and_then(|raw| raw.split_once('-'))
            .ok_or(BAD_RANGE)?;
        let start = decimal(start)?;
        if start >= size {
            return Err(BAD_RANGE);
        }
        let end = if end.is_empty() {
            size - 1
        } else {
            decimal(end)?
        };
        let cap = start.checked_add(MAX_RANGE - 1).ok_or(BAD_RANGE)?;
        if end < start {
            return Err(BAD_RANGE);
        }
        Ok(Self {
            start,
            end: end.min(cap).min(size - 1),
        })
    }

    pub(super) fn length(self) -> u64 {
        self.end - self.start + 1
    }

    pub(super) fn header(self) -> String {
        format!("bytes={}-{}", self.start, self.end)
    }

    pub(super) fn content_range(self, size: u64) -> String {
        format!("bytes {}-{}/{size}", self.start, self.end)
    }
}

fn decimal(text: &str) -> Result<u64, StatusCode> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BAD_RANGE);
    }
    text.parse().map_err(|_| BAD_RANGE)
}

pub(super) fn range_error(size: u64) -> axum::response::Response {
    use axum::response::IntoResponse;
    (
        BAD_RANGE,
        [(header::CONTENT_RANGE, format!("bytes */{size}"))],
    )
        .into_response()
}
