//! Parse ordinary comment tags without resolving or authorizing them.

use serde::{Deserialize, Serialize};

mod marks {
    include!("mention_marks.rs");
}

pub const PARSER_VERSION: &str = "ordinary-mentions-1";
pub const MAX_BODY: usize = 65_536;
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
    let points: Vec<_> = body.char_indices().collect();
    let offset = |index: usize| points.get(index).map_or(body.len(), |p| p.0);
    let mut tokens = Vec::new();
    let mut index = 0;
    while let Some(&(_, point)) = points.get(index) {
        if point == '`' || (point == '~' && fence_start(&points, index)) {
            let first = preceding(&points, index, '\\');
            if (index - first).is_multiple_of(2) {
                let end = run_end(&points, index, point);
                if point == '`' || end - index >= 3 {
                    index = literal_end(&points, point, index, end);
                    continue;
                }
            }
        }
        if point != '@' {
            index += 1;
            continue;
        }
        let before = preceding(&points, index, '\\');
        let boundary = before == 0 || {
            let previous = points[before - 1].1;
            previous.is_whitespace() || "([{\"'".contains(previous)
        };
        if !boundary || !(index - before).is_multiple_of(2) {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        let braced = points.get(index).is_some_and(|p| p.1 == '{');
        index += usize::from(braced);
        let query_start = index;
        while points.get(index).is_some_and(|p| {
            if braced {
                !matches!(p.1, '{' | '}' | '\\') && !newline(p.1)
            } else {
                bare(p.1)
            }
        }) {
            index += 1;
        }
        if index == query_start
            || (braced
                && (points.get(index).is_none_or(|p| p.1 != '}')
                    || points[query_start].1.is_whitespace()
                    || points[index - 1].1.is_whitespace()))
        {
            return Err(InvalidSyntax);
        }
        let query = &body[offset(query_start)..offset(index)];
        if query.len() > 4_000 || tokens.len() == MAX_MENTIONS {
            return Err(InvalidSyntax);
        }
        index += usize::from(braced);
        tokens.push(Token {
            start: offset(start),
            end: offset(index),
            query,
        });
    }
    Ok(tokens)
}

fn bare(point: char) -> bool {
    point.is_alphanumeric()
        || matches!(point, '_' | '-')
        || marks::RANGES
            .get(marks::RANGES.partition_point(|range| range.1 < point as u32))
            .is_some_and(|range| range.0 <= point as u32)
}

fn newline(point: char) -> bool {
    matches!(
        point,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn preceding(points: &[(usize, char)], mut index: usize, point: char) -> usize {
    while index > 0 && points[index - 1].1 == point {
        index -= 1;
    }
    index
}

fn run_end(points: &[(usize, char)], mut index: usize, point: char) -> usize {
    while points.get(index).is_some_and(|p| p.1 == point) {
        index += 1;
    }
    index
}

fn fence_start(points: &[(usize, char)], index: usize) -> bool {
    let before = preceding(points, index, ' ');
    index - before <= 3 && (before == 0 || newline(points[before - 1].1))
}

fn literal_end(points: &[(usize, char)], point: char, start: usize, end: usize) -> usize {
    let width = end - start;
    let fenced = width >= 3 && fence_start(points, start);
    let mut index = end;
    while let Some(&(_, mark)) = points.get(index) {
        if mark != point {
            index += 1;
            continue;
        }
        let next = run_end(points, index, point);
        let size = next - index;
        if (!fenced && size == width)
            || (fenced
                && size >= width
                && fence_start(points, index)
                && points
                    .get(run_end(points, next, ' '))
                    .is_none_or(|p| newline(p.1)))
        {
            return next;
        }
        index = next;
    }
    points.len()
}
