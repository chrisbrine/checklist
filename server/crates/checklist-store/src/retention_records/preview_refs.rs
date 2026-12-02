use super::failure;
use crate::projects::Fault;
use checklist_domain::identity::Digest;
use futures_util::TryStreamExt;
use ring::digest::{Context, SHA256};
use serde::de::IgnoredAny;
use sqlx::PgConnection;
use std::collections::HashSet;
use std::io::{self, Cursor, Read};
use tokio::sync::mpsc;
use uuid::Uuid;

const PAGE: i64 = 16;

#[derive(sqlx::FromRow)]
struct Preview {
    project: String,
    id: String,
    alias: String,
    source: String,
    inline: Vec<u8>,
    #[sqlx(flatten)]
    body: Body,
}

#[derive(sqlx::FromRow)]
struct LargeRecord {
    project: String,
    source: String,
    inline: Option<Vec<u8>>,
    #[sqlx(flatten)]
    body: Body,
}

#[derive(sqlx::FromRow)]
struct Body {
    payload: Option<Uuid>,
    bytes: Option<i64>,
    sha: Option<Vec<u8>>,
    parts: Option<i32>,
}

/// Read the entire corpus at the caller's snapshot or under its corpus lock.
/// The only retained data from a body are the requested tokens it names.
pub(super) async fn matches<'a>(
    db: &mut PgConnection,
    targets: &HashSet<&'a str>,
    skip: impl Fn(&str, &str) -> bool,
    mut visit: impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    if targets.is_empty() {
        return Ok(());
    }
    let token_limit = token_limit(targets);
    let mut cursor = (String::new(), String::new());
    loop {
        let page = sqlx::query_as::<_, Preview>(
            "SELECT p.project_id::text AS project,p.id::text,p.preview_id::text AS alias,
                    checklist.epic_reference_source_id('cleanup_previews','record',jsonb_build_object('id',p.id))::text AS source,
                    convert_to((to_jsonb(p)-'id'-'preview_id')::text,'UTF8') AS inline,p.payload_id AS payload,
                    b.bytes::bigint,b.sha256::bytea AS sha,b.part_count AS parts
             FROM checklist.cleanup_previews p LEFT JOIN checklist.payloads b ON b.id=p.payload_id
             WHERE (p.project_id,p.id)>($1::text COLLATE \"C\",$2::text COLLATE \"C\")
             ORDER BY p.project_id,p.id LIMIT $3",
        )
        .bind(&cursor.0)
        .bind(&cursor.1)
        .bind(PAGE)
        .fetch_all(&mut *db)
        .await?;
        let Some(last) = page.last() else {
            return Ok(());
        };
        cursor = (last.project.clone(), last.id.clone());
        for row in page {
            if skip(&row.project, &row.source) {
                continue;
            }
            let mut finder = Strings::new(targets, token_limit);
            finder.read(&row.inline)?;
            finder.end_document()?;
            read_body(db, &row.body, &mut finder, false).await?;
            if !finder.found.is_empty() {
                // The envelope identifies the detached payload, and its
                // checked SHA identifies the exact body under that ID.
                let hash = source_hash(&row.inline, &row.body, &row.alias)?;
                visit(row.project, row.source, hash, finder.found)?;
            }
        }
    }
}

/// The Epic index has a lower inline parsing budget than the payload schema.
/// Prove these detached records against this retention plan's exact tokens.
pub(super) async fn large_records<'a>(
    db: &mut PgConnection,
    targets: &HashSet<&'a str>,
    mut visit: impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    if targets.is_empty() {
        return Ok(());
    }
    let token_limit = token_limit(targets);
    let mut cursor = (String::new(), String::new());
    loop {
        let page = sqlx::query_as::<_, LargeRecord>(include_str!("large_record_refs.sql"))
            .bind(&cursor.0)
            .bind(&cursor.1)
            .bind(PAGE)
            .fetch_all(&mut *db)
            .await?;
        let Some(last) = page.last() else {
            return Ok(());
        };
        cursor = (last.project.clone(), last.source.clone());
        for row in page {
            let inline = row.inline.as_deref().ok_or_else(|| unproved(()))?;
            let mut finder = Strings::new(targets, token_limit);
            finder.read(inline)?;
            finder.end_document()?;
            read_body(db, &row.body, &mut finder, true).await?;
            if !finder.found.is_empty() {
                let hash = source_hash(inline, &row.body, "")?;
                visit(row.project, row.source, hash, finder.found)?;
            }
        }
    }
}

fn token_limit(targets: &HashSet<&str>) -> usize {
    // A single decoded byte can take up to six encoded bytes (\uXXXX).
    2 + 6 * targets.iter().map(|token| token.len()).max().unwrap_or(0)
}

fn source_hash(inline: &[u8], body: &Body, alias: &str) -> Result<Digest, Fault> {
    let mut hash = Context::new(&SHA256);
    hash.update(inline);
    if let Some(sha) = &body.sha {
        hash.update(sha);
    }
    hash.update(alias.as_bytes());
    Digest::from_slice(hash.finish().as_ref()).map_err(unproved)
}

async fn read_body(
    db: &mut PgConnection,
    body: &Body,
    finder: &mut Strings<'_, '_>,
    validate_json: bool,
) -> Result<(), Fault> {
    let Some(payload) = body.payload else {
        return Ok(());
    };
    // The overflow body did not pass the index's JSON parse. Check its
    // syntax with an iterative parser and at most one queued payload part.
    let validator = validate_json.then(|| {
        let (send, incoming) = mpsc::channel(1);
        let task = tokio::task::spawn_blocking(move || {
            serde_json::from_reader::<_, IgnoredAny>(JsonParts {
                incoming,
                part: Cursor::default(),
                utf8_tail: Vec::new(),
            })
        });
        (send, task)
    });
    let mut parts = sqlx::query_as::<_, (i32, Vec<u8>)>(
        "SELECT ordinal,data FROM checklist.payload_parts WHERE payload_id=$1 ORDER BY ordinal",
    )
    .bind(payload)
    .fetch(db);
    let mut hash = Context::new(&SHA256);
    let (mut count, mut bytes) = (0, 0);
    while let Some((ordinal, data)) = parts.try_next().await? {
        if ordinal != count {
            return Err(unproved(()));
        }
        count += 1;
        bytes += data.len() as i64;
        hash.update(&data);
        finder.read(&data)?;
        if let Some((send, _)) = &validator {
            send.send(data).await.map_err(unproved)?;
        }
    }
    if body.parts != Some(count)
        || body.bytes != Some(bytes)
        || body.sha.as_deref() != Some(hash.finish().as_ref())
    {
        return Err(unproved(()));
    }
    if let Some((send, task)) = validator {
        drop(send);
        task.await.map_err(unproved)?.map_err(unproved)?;
    }
    finder.end_document()
}

struct JsonParts {
    incoming: mpsc::Receiver<Vec<u8>>,
    part: Cursor<Vec<u8>>,
    utf8_tail: Vec<u8>,
}

impl Read for JsonParts {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if into.is_empty() {
            return Ok(0);
        }
        if self.part.position() == self.part.get_ref().len() as u64 {
            let Some(data) = self.incoming.blocking_recv() else {
                return if self.utf8_tail.is_empty() {
                    Ok(0)
                } else {
                    Err(io::ErrorKind::InvalidData.into())
                };
            };
            check_utf8_part(&mut self.utf8_tail, &data)?;
            self.part = Cursor::new(data);
        }
        self.part.read(into)
    }
}

// IgnoredAny checks JSON syntax without decoding discarded strings. Validate
// the UTF-8 separately, carrying at most three trailing bytes between parts.
fn check_utf8_part(tail: &mut Vec<u8>, mut data: &[u8]) -> io::Result<()> {
    if let Some(first) = tail.first() {
        let missing = first.leading_ones() as usize - tail.len();
        let (head, rest) = data.split_at(data.len().min(missing));
        tail.extend_from_slice(head);
        if head.len() < missing {
            return Ok(());
        }
        str::from_utf8(tail).map_err(|_| io::ErrorKind::InvalidData)?;
        tail.clear();
        data = rest;
    }
    if let Err(error) = str::from_utf8(data) {
        if error.error_len().is_some() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        tail.extend_from_slice(&data[error.valid_up_to()..]);
    }
    Ok(())
}

fn unproved<T>(_: T) -> Fault {
    failure("PURGE_LIMIT")
}

/// In JSON every quoted token is a key or a string value, at any depth.
/// Published payloads are JSON. Decode each potential match independently
/// and keep scanning across part boundaries, without building a JSON tree.
struct Strings<'a, 'b> {
    targets: &'b HashSet<&'a str>,
    found: HashSet<&'a str>,
    token: Vec<u8>,
    limit: usize,
    quoted: bool,
    escape: Escape,
    has_escape: bool,
}

#[derive(Clone, Copy)]
enum Escape {
    None,
    AfterBackslash {
        low_surrogate: bool,
    },
    Unicode {
        value: u16,
        remaining: u8,
        low_surrogate: bool,
    },
    NeedLowSurrogate,
}

impl<'a, 'b> Strings<'a, 'b> {
    fn new(targets: &'b HashSet<&'a str>, limit: usize) -> Self {
        Self {
            targets,
            found: HashSet::new(),
            token: Vec::new(),
            limit,
            quoted: false,
            escape: Escape::None,
            has_escape: false,
        }
    }

    fn read(&mut self, data: &[u8]) -> Result<(), Fault> {
        for &byte in data {
            if !self.quoted {
                if byte == b'"' {
                    self.quoted = true;
                    self.has_escape = false;
                    self.token.clear();
                    self.token.push(byte);
                }
                continue;
            }
            if self.token.len() <= self.limit {
                self.token.push(byte);
            }
            // Check escapes even after the string outgrows the lookup buffer.
            self.escape = match (self.escape, byte) {
                (Escape::None, b'\\') => {
                    self.has_escape = true;
                    Escape::AfterBackslash {
                        low_surrogate: false,
                    }
                }
                (Escape::None, b'"') => {
                    self.end_string()?;
                    Escape::None
                }
                (Escape::None, _) => Escape::None,
                (Escape::NeedLowSurrogate, b'\\') => Escape::AfterBackslash {
                    low_surrogate: true,
                },
                (Escape::AfterBackslash { low_surrogate }, b'u') => Escape::Unicode {
                    value: 0,
                    remaining: 4,
                    low_surrogate,
                },
                (
                    Escape::AfterBackslash {
                        low_surrogate: false,
                    },
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't',
                ) => Escape::None,
                (
                    Escape::Unicode {
                        value,
                        remaining,
                        low_surrogate,
                    },
                    digit,
                ) => {
                    let digit = char::from(digit).to_digit(16).ok_or_else(|| unproved(()))?;
                    let value = (value << 4) | digit as u16;
                    if remaining > 1 {
                        Escape::Unicode {
                            value,
                            remaining: remaining - 1,
                            low_surrogate,
                        }
                    } else {
                        match (value, low_surrogate) {
                            (0xdc00..=0xdfff, true) => Escape::None,
                            (_, true) | (0xdc00..=0xdfff, false) => return Err(unproved(())),
                            (0xd800..=0xdbff, false) => Escape::NeedLowSurrogate,
                            (_, false) => Escape::None,
                        }
                    }
                }
                _ => return Err(unproved(())),
            };
        }
        Ok(())
    }

    fn end_string(&mut self) -> Result<(), Fault> {
        self.quoted = false;
        if self.token.len() > self.limit {
            return Ok(());
        }
        let decoded;
        let value = if self.has_escape {
            decoded = serde_json::from_slice::<String>(&self.token).map_err(unproved)?;
            decoded.as_str()
        } else {
            str::from_utf8(&self.token[1..self.token.len() - 1]).map_err(unproved)?
        };
        if let Some(&target) = self.targets.get(value) {
            self.found.insert(target);
        }
        Ok(())
    }

    fn end_document(&self) -> Result<(), Fault> {
        if self.quoted {
            Err(unproved(()))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surrogate_validation_is_independent_of_string_length() {
        let targets = HashSet::from(["referenced-note"]);
        let limit = token_limit(&targets);
        let padding = "x".repeat(2_100_000);
        for prefix in ["", padding.as_str()] {
            for (suffix, valid) in [
                (r"\uD83D\uDE00tail", true),
                (r"\uD83D", false),
                (r"\uDE00", false),
            ] {
                let mut finder = Strings::new(&targets, limit);
                finder
                    .read(br#"{"note_id":"referenced-note","pad":""#)
                    .unwrap();
                finder.read(prefix.as_bytes()).unwrap();
                let result = suffix
                    .as_bytes()
                    .chunks(1)
                    .try_for_each(|part| finder.read(part))
                    .and_then(|()| finder.read(br#""}"#))
                    .and_then(|()| finder.end_document());

                if valid {
                    result.unwrap();
                    assert_eq!(finder.found, targets);
                } else {
                    assert!(
                        matches!(result, Err(Fault::Rule("PURGE_LIMIT", _))),
                        "accepted {suffix} after {} bytes",
                        prefix.len()
                    );
                }
                assert!(finder.token.len() <= limit + 1);
            }
        }
    }

    #[test]
    fn oversized_strings_require_adjacent_surrogates_and_valid_escapes() {
        let targets = HashSet::from(["x"]);
        let limit = token_limit(&targets);
        for (suffix, valid) in [
            (r"\ud800\udc00\uDbFf\uDfFf", true),
            (r"\\uD800", true),
            (r"\uD800x\uDC00", false),
            (r"\uD800\n\uDC00", false),
            (r"\uD800\u0041", false),
            (r"\uD800\uD800\uDC00", false),
            (r"\uD800\\uDC00", false),
            (r"\u00G0", false),
            (r"\q", false),
        ] {
            let mut finder = Strings::new(&targets, limit);
            let document = format!(r#"["{}{suffix}"]"#, "x".repeat(limit));
            let result = finder
                .read(document.as_bytes())
                .and_then(|()| finder.end_document());
            assert_eq!(result.is_ok(), valid, "{suffix}");
        }
    }
}
