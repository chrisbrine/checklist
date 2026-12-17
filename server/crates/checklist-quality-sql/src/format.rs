use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

pub(crate) const MAX_VARIANTS: usize = 48;

const UTILITY_PREFIXES: &[&str] = &[
    "CREATE ",
    "DROP ",
    "ALTER ",
    "REVOKE ",
    "GRANT ",
    "SET ",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "SAVEPOINT",
    "RELEASE ",
    "RESET ",
    "DISCARD ",
    "ANALYZE",
    "VACUUM",
    "TRUNCATE",
    "LOCK ",
    "COMMENT ",
    "LISTEN ",
    "NOTIFY ",
    "UNLISTEN ",
    "REFRESH ",
    "COPY ",
    "DO ",
    "CALL ",
    "DEALLOCATE",
    "PREPARE ",
    "EXECUTE ",
    "SHOW ",
    "REINDEX",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Val {
    Str(String, Option<String>),
    Tuple(Vec<Val>),
    List(Vec<Vec<Val>>),
    Unresolved(String),
}

impl Val {
    pub(crate) fn str_val(text: impl Into<String>) -> Self {
        Self::Str(text.into(), None)
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text, _) => Some(text.as_str()),
            _ => None,
        }
    }
}

pub(crate) fn normalize_sql(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'\'' {
            let end = scan_sql_string(bytes, idx);
            out.push_str(&sql[idx..end]);
            idx = end;
        } else if bytes[idx..].starts_with(b"--") {
            idx = skip_to_newline(bytes, idx + 2);
        } else if bytes[idx..].starts_with(b"/*") {
            out.push(' ');
            idx = skip_block_comment(bytes, idx + 2);
        } else if bytes[idx].is_ascii_whitespace() {
            out.push(' ');
            idx = skip_ascii_ws(bytes, idx + 1);
        } else {
            let step = sql[idx..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&sql[idx..idx + step]);
            idx += step;
        }
    }
    out.trim().trim_end_matches(';').trim_end().to_owned()
}

fn scan_sql_string(bytes: &[u8], start: usize) -> usize {
    let mut idx = start + 1;
    while idx < bytes.len() {
        if bytes[idx] != b'\'' {
            idx += 1;
            continue;
        }
        if bytes.get(idx + 1) != Some(&b'\'') {
            return idx + 1;
        }
        idx += 2;
    }
    bytes.len()
}

fn skip_to_newline(bytes: &[u8], mut idx: usize) -> usize {
    while idx < bytes.len() && bytes[idx] != b'\n' {
        idx += 1;
    }
    idx
}

fn skip_ascii_ws(bytes: &[u8], mut idx: usize) -> usize {
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    idx
}

fn skip_block_comment(bytes: &[u8], mut idx: usize) -> usize {
    while idx + 1 < bytes.len() {
        if bytes[idx] == b'*' && bytes[idx + 1] == b'/' {
            return idx + 2;
        }
        idx += 1;
    }
    bytes.len()
}

pub(crate) fn is_utility_ddl(normalized: &str) -> bool {
    let upper = normalized.trim_start().to_ascii_uppercase();
    UTILITY_PREFIXES
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

pub(crate) fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut acc, b| {
            acc.push_str(&format!("{b:02x}"));
            acc
        })
}

pub(crate) fn statement_id(normalized: &str) -> String {
    sha256_hex(normalized)[..12].to_owned()
}

pub(crate) fn product<T: Clone>(lists: &[Vec<T>]) -> Vec<Vec<T>> {
    let mut out = vec![Vec::new()];
    for list in lists {
        out = expand_product(&out, list);
    }
    out
}

fn expand_product<T: Clone>(prefixes: &[Vec<T>], items: &[T]) -> Vec<Vec<T>> {
    let mut next = Vec::new();
    for prefix in prefixes {
        extend_prefix(prefix, items, &mut next);
        if next.len() >= MAX_VARIANTS {
            return next;
        }
    }
    next
}

fn extend_prefix<T: Clone>(prefix: &[T], items: &[T], out: &mut Vec<Vec<T>>) {
    for item in items {
        if out.len() >= MAX_VARIANTS {
            return;
        }
        let mut combo = prefix.to_vec();
        combo.push(item.clone());
        out.push(combo);
    }
}

pub(crate) fn interpolate_format(
    fmt: &str,
    positional: &[Vec<Val>],
    named: &BTreeMap<String, Vec<Val>>,
    implicit: &mut dyn FnMut(&str) -> Vec<Val>,
) -> Vec<Val> {
    let mut pieces: Vec<Vec<String>> = Vec::new();
    let mut lit = String::new();
    let mut pos = 0usize;
    let bytes = fmt.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx..].starts_with(b"{{") || bytes[idx..].starts_with(b"}}") {
            lit.push(bytes[idx] as char);
            idx += 2;
        } else if bytes[idx] == b'{'
            && let Some(rel) = fmt[idx + 1..].find('}')
        {
            pieces.push(vec![std::mem::take(&mut lit)]);
            let spec = fmt[idx + 1..idx + 1 + rel].split(':').next().unwrap_or("");
            pieces.push(resolve_slot(spec, &mut pos, positional, named, implicit));
            idx += rel + 2;
        } else {
            let step = fmt[idx..].chars().next().map_or(1, char::len_utf8);
            lit.push_str(&fmt[idx..idx + step]);
            idx += step;
        }
    }
    pieces.push(vec![lit]);
    product(&pieces)
        .into_iter()
        .map(|combo| Val::str_val(combo.concat()))
        .collect()
}

fn resolve_slot(
    spec: &str,
    pos: &mut usize,
    positional: &[Vec<Val>],
    named: &BTreeMap<String, Vec<Val>>,
    implicit: &mut dyn FnMut(&str) -> Vec<Val>,
) -> Vec<String> {
    let (label, vals) = if spec.is_empty() {
        let cur = *pos;
        *pos += 1;
        (format!("arg{}", cur + 1), positional.get(cur).cloned())
    } else if let Ok(index) = spec.parse::<usize>() {
        (format!("arg{spec}"), positional.get(index).cloned())
    } else if let Some(found) = named.get(spec) {
        (spec.to_owned(), Some(found.clone()))
    } else {
        (spec.to_owned(), Some(implicit(spec)))
    };
    let rendered: Vec<String> = vals
        .unwrap_or_default()
        .into_iter()
        .map(|val| match val {
            Val::Str(text, _) => text,
            _ => format!("⟨{label}⟩"),
        })
        .collect();
    if rendered.is_empty() {
        vec![format!("⟨{label}⟩")]
    } else {
        rendered
    }
}
