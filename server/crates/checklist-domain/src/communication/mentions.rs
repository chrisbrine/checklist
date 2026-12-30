//! Parse ordinary comment tags without resolving or authorizing them.

use serde::{Deserialize, Serialize};

mod marks {
    include!("mention_marks.rs");
}

pub const PARSER_VERSION: &str = "ordinary-mentions-1";
const MAX_BODY: usize = 65_536;
pub const MAX_MENTIONS: usize = 50;

pub struct Token<'a> {
    pub start: usize,
    pub end: usize,
    pub query: &'a str,
}

#[derive(Debug)]
pub struct InvalidSyntax;

#[derive(Clone, Debug, Deserialize, Serialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    Ticket {
        task_id: String,
    },
    Session {
        session_id: String,
        authorization_generation: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub start: usize,
    pub end: usize,
    pub target: Target,
}

pub fn parse(body: &str) -> Result<Vec<Token<'_>>, InvalidSyntax> {
    if body.len() > MAX_BODY {
        return Err(InvalidSyntax);
    }
    if !body.contains('@') {
        return Ok(Vec::new());
    }
    let bytes = body.as_bytes();
    let mut tokens = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let byte = bytes[pos];
        if let Some(end) = literal_at(body, byte, pos) {
            pos = end;
        } else if byte == b'@' && mention_boundary(body, pos) {
            pos = push_mention(&mut tokens, body, pos)?;
        } else {
            pos += body[pos..].chars().next().map_or(1, char::len_utf8);
        }
    }
    Ok(tokens)
}

fn push_mention<'a>(
    tokens: &mut Vec<Token<'a>>,
    body: &'a str,
    pos: usize,
) -> Result<usize, InvalidSyntax> {
    let (token, end) = mention_at(body, pos)?;
    if tokens.len() == MAX_MENTIONS {
        return Err(InvalidSyntax);
    }
    tokens.push(token);
    Ok(end)
}

fn mention_at(body: &str, start: usize) -> Result<(Token<'_>, usize), InvalidSyntax> {
    let bytes = body.as_bytes();
    let mut pos = start + 1;
    let braced = bytes.get(pos) == Some(&b'{');
    pos += usize::from(braced);
    let query_start = pos;
    pos = body[pos..]
        .find(|ch| {
            if braced {
                matches!(ch, '{' | '}' | '\\') || newline(ch)
            } else {
                !bare(ch)
            }
        })
        .map_or(body.len(), |rel| pos + rel);
    let query = &body[query_start..pos];
    if query.is_empty()
        || query.len() > 4_000
        || (braced && (bytes.get(pos) != Some(&b'}') || query.trim() != query))
    {
        return Err(InvalidSyntax);
    }
    pos += usize::from(braced);
    Ok((
        Token {
            start,
            end: pos,
            query,
        },
        pos,
    ))
}

fn mention_boundary(body: &str, pos: usize) -> bool {
    let before = preceding_byte(body.as_bytes(), pos, b'\\');
    (pos - before).is_multiple_of(2)
        && (before == 0
            || body[..before]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_whitespace() || "([{\"'".contains(ch)))
}

fn literal_at(body: &str, byte: u8, pos: usize) -> Option<usize> {
    let bytes = body.as_bytes();
    if (byte != b'`' && !(byte == b'~' && fence_start(body, pos)))
        || !(pos - preceding_byte(bytes, pos, b'\\')).is_multiple_of(2)
    {
        return None;
    }
    let end = run_end_byte(bytes, pos, byte);
    (byte == b'`' || end - pos >= 3).then(|| literal_end(body, byte, pos, end))
}

fn bare(point: char) -> bool {
    let cp = point as u32;
    point.is_alphanumeric()
        || matches!(point, '_' | '-')
        || marks::RANGES
            .get(marks::RANGES.partition_point(|r| r.1 < cp))
            .is_some_and(|r| r.0 <= cp)
}

fn newline(point: char) -> bool {
    matches!(
        point,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn preceding_byte(bytes: &[u8], pos: usize, needle: u8) -> usize {
    bytes[..pos]
        .iter()
        .rposition(|&b| b != needle)
        .map_or(0, |i| i + 1)
}

fn run_end_byte(bytes: &[u8], pos: usize, needle: u8) -> usize {
    bytes[pos..]
        .iter()
        .position(|&b| b != needle)
        .map_or(bytes.len(), |r| pos + r)
}

fn fence_start(body: &str, pos: usize) -> bool {
    let before = preceding_byte(body.as_bytes(), pos, b' ');
    pos - before <= 3 && (before == 0 || body[..before].chars().next_back().is_some_and(newline))
}

fn literal_end(body: &str, byte: u8, start: usize, end: usize) -> usize {
    let (bytes, width) = (body.as_bytes(), end - start);
    let fenced = width >= 3 && fence_start(body, start);
    let mut pos = end;
    while let Some(rel) = bytes[pos..].iter().position(|&b| b == byte) {
        pos += rel;
        let next = run_end_byte(bytes, pos, byte);
        let size = next - pos;
        let at_eol = body[run_end_byte(bytes, next, b' ')..]
            .chars()
            .next()
            .is_none_or(newline);
        if (!fenced && size == width)
            || (fenced && size >= width && fence_start(body, pos) && at_eol)
        {
            return next;
        }
        pos = next;
    }
    bytes.len()
}
