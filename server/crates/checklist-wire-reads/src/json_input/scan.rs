//! Single-pass JSON object-key scanning and token-preserving canonicalization.

use std::borrow::Cow;

const MAX_DEPTH: usize = 128;

/// True when `raw` is a JSON object whose top-level keys include `target`,
/// ignoring any nested objects or string values that happen to contain the same text.
pub fn has_top_level_json_key(raw: &str, target: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut pos = skip_ws(bytes, 0);
    if bytes.get(pos) != Some(&b'{') {
        return false;
    }
    pos += 1;
    loop {
        pos = skip_ws(bytes, pos);
        if bytes.get(pos) != Some(&b'"') {
            return false;
        }
        let Some((end, escaped)) = scan_string(bytes, pos) else {
            return false;
        };
        let matched = if escaped {
            serde_json::from_str::<String>(&raw[pos..end]).is_ok_and(|key| key == target)
        } else {
            &raw[pos + 1..end - 1] == target
        };
        if matched {
            return true;
        }
        pos = skip_ws(bytes, end);
        if bytes.get(pos) != Some(&b':') {
            return false;
        }
        let Some(next) = skip_value(bytes, pos + 1) else {
            return false;
        };
        pos = next;
    }
}

pub fn is_empty_json_object(raw: &str) -> bool {
    raw.trim()
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .is_some_and(|inner| inner.trim().is_empty())
}

/// Canonicalize a JSON value in a single pass while preserving original numeric tokens
/// via `format_number`.
pub fn canonicalize_json(raw: &str, format_number: fn(&str) -> Option<String>) -> Option<String> {
    let mut scanner = Scanner {
        raw,
        bytes: raw.as_bytes(),
        pos: 0,
        format_number,
    };
    let mut out = String::with_capacity(raw.len());
    scanner.write_value(&mut out, 0)?;
    scanner.skip_ws();
    (scanner.pos == scanner.bytes.len()).then_some(out)
}

fn skip_ws(bytes: &[u8], mut pos: usize) -> usize {
    while matches!(bytes.get(pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        pos += 1;
    }
    pos
}

fn scan_string(bytes: &[u8], start: usize) -> Option<(usize, bool)> {
    let mut pos = start + 1;
    let mut escaped = false;
    while let Some(&byte) = bytes.get(pos) {
        if byte == b'\\' {
            escaped = true;
            pos += 2;
            continue;
        }
        if byte == b'"' {
            return Some((pos + 1, escaped));
        }
        pos += 1;
    }
    None
}

fn skip_value(bytes: &[u8], mut pos: usize) -> Option<usize> {
    let mut depth = 0usize;
    while let Some(&byte) = bytes.get(pos) {
        match byte {
            b'"' => pos = scan_string(bytes, pos)?.0,
            b'{' | b'[' => {
                depth += 1;
                pos += 1;
            }
            b'}' | b']' if depth == 0 => return None,
            b'}' | b']' => {
                depth -= 1;
                pos += 1;
            }
            b',' if depth == 0 => return Some(pos + 1),
            _ => pos += 1,
        }
    }
    None
}

struct Scanner<'a> {
    raw: &'a str,
    bytes: &'a [u8],
    pos: usize,
    format_number: fn(&str) -> Option<String>,
}

impl<'a> Scanner<'a> {
    fn skip_ws(&mut self) {
        self.pos = skip_ws(self.bytes, self.pos);
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn write_value(&mut self, out: &mut String, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'{' => self.write_object(out, depth + 1),
            b'[' => self.write_array(out, depth + 1),
            b'"' => self.write_string(out),
            b'-' | b'0'..=b'9' => self.write_number(out),
            b't' => self.write_literal("true", out),
            b'f' => self.write_literal("false", out),
            b'n' => self.write_literal("null", out),
            _ => None,
        }
    }

    fn write_literal(&mut self, lit: &str, out: &mut String) -> Option<()> {
        self.raw[self.pos..].starts_with(lit).then(|| {
            self.pos += lit.len();
            out.push_str(lit);
        })
    }

    fn write_number(&mut self, out: &mut String) -> Option<()> {
        let start = self.pos;
        while matches!(
            self.peek(),
            Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
        ) {
            self.pos += 1;
        }
        out.push_str(&(self.format_number)(&self.raw[start..self.pos])?);
        Some(())
    }

    fn parse_string_slice(&mut self) -> Option<(&'a str, bool)> {
        if self.peek() != Some(b'"') {
            return None;
        }
        let start = self.pos;
        let (end, escaped) = scan_string(self.bytes, start)?;
        self.pos = end;
        Some((&self.raw[start..end], escaped))
    }

    fn write_string(&mut self, out: &mut String) -> Option<()> {
        let (slice, escaped) = self.parse_string_slice()?;
        if !escaped {
            out.push_str(slice);
            return Some(());
        }
        let decoded: String = serde_json::from_str(slice).ok()?;
        out.push_str(&serde_json::to_string(&decoded).expect("string JSON serialization"));
        Some(())
    }

    fn parse_key(&mut self) -> Option<Cow<'a, str>> {
        self.skip_ws();
        let (slice, escaped) = self.parse_string_slice()?;
        if escaped {
            serde_json::from_str::<String>(slice).ok().map(Cow::Owned)
        } else {
            Some(Cow::Borrowed(&slice[1..slice.len() - 1]))
        }
    }

    fn write_array(&mut self, out: &mut String, depth: usize) -> Option<()> {
        self.pos += 1;
        out.push('[');
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            out.push(']');
            return Some(());
        }
        write_array_items(self, out, depth)
    }

    fn write_object(&mut self, out: &mut String, depth: usize) -> Option<()> {
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            out.push_str("{}");
            return Some(());
        }
        let mut entries = parse_object_entries(self, depth)?;
        entries.sort_by(|(a, _), (b, _)| a.cmp(b));
        write_sorted_entries(out, entries);
        Some(())
    }
}

fn write_array_items(s: &mut Scanner<'_>, out: &mut String, depth: usize) -> Option<()> {
    let mut first = true;
    loop {
        if !std::mem::replace(&mut first, false) {
            out.push(',');
        }
        s.write_value(out, depth)?;
        s.skip_ws();
        let byte = s.peek()?;
        s.pos += 1;
        if byte == b']' {
            out.push(']');
            return Some(());
        }
        if byte != b',' {
            return None;
        }
    }
}

fn parse_object_entries<'a>(
    s: &mut Scanner<'a>,
    depth: usize,
) -> Option<Vec<(Cow<'a, str>, String)>> {
    let mut entries = Vec::new();
    loop {
        let key = s.parse_key()?;
        s.skip_ws();
        (s.peek() == Some(b':')).then_some(())?;
        s.pos += 1;
        let mut val = String::new();
        s.write_value(&mut val, depth)?;
        entries.push((key, val));
        s.skip_ws();
        let byte = s.peek()?;
        s.pos += 1;
        if byte == b'}' {
            return Some(entries);
        }
        if byte != b',' {
            return None;
        }
    }
}

fn write_sorted_entries(out: &mut String, entries: Vec<(Cow<'_, str>, String)>) {
    out.push('{');
    for (index, (key, val)) in entries.into_iter().enumerate() {
        out.push_str(if index == 0 { "" } else { "," });
        out.push_str(&serde_json::to_string(key.as_ref()).expect("string JSON serialization"));
        out.push(':');
        out.push_str(&val);
    }
    out.push('}');
}
