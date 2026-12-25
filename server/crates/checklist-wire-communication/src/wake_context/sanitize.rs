use std::{iter::Peekable, str::Chars};

pub(super) fn clean_opt(value: Option<&str>, max_bytes: usize) -> Option<String> {
    sanitize_inline(value?, max_bytes)
}

pub(super) fn sanitize_inline(input: &str, max_bytes: usize) -> Option<String> {
    let clean = collapse_whitespace(&strip_ansi_escapes(input));
    if clean.is_empty() {
        return None;
    }
    if clean.len() <= max_bytes {
        return Some(clean);
    }
    let keep = max_bytes.saturating_sub(3);
    let (short, _) = truncate_utf8(&clean, keep);
    Some(format!("{short}..."))
}

pub(super) fn sanitize_excerpt(
    input: &str,
    already_truncated: bool,
    max_bytes: usize,
    max_lines: usize,
) -> (Option<String>, bool) {
    let normalized = strip_ansi_escapes(input)
        .replace("\r\n", "\n")
        .replace(['\r', '\u{2028}', '\u{2029}'], "\n");
    let mut lines = Vec::new();
    let mut truncated = already_truncated;
    for raw in normalized.split('\n') {
        let line = collapse_whitespace(raw);
        if line.is_empty() {
            continue;
        }
        if lines.len() >= max_lines {
            truncated = true;
            break;
        }
        lines.push(line);
    }
    if lines.is_empty() {
        return (None, already_truncated);
    }
    let joined = lines.join("\n");
    let (prefix, cut) = truncate_utf8(&joined, max_bytes);
    let excerpt = if cut {
        prefix.trim_end_matches('\n').to_owned()
    } else {
        joined
    };
    ((!excerpt.is_empty()).then_some(excerpt), truncated || cut)
}

fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() || matches!(ch, '\u{2028}' | '\u{2029}') {
            pending_space = !out.is_empty();
            continue;
        }
        if is_disallowed(ch) {
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

fn is_disallowed(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

fn truncate_utf8(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let end = text.floor_char_boundary(max_bytes);
    (text[..end].trim_end(), true)
}

fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => skip_esc_sequence(&mut chars),
            '\u{009b}' => skip_csi(&mut chars),
            '\u{0090}' | '\u{0098}' | '\u{009d}' | '\u{009e}' | '\u{009f}' => {
                skip_st_sequence(&mut chars);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn skip_esc_sequence(chars: &mut Peekable<Chars<'_>>) {
    let Some(&next) = chars.peek() else {
        return;
    };
    match next {
        '[' => {
            chars.next();
            skip_csi(chars);
        }
        ']' | 'P' | 'X' | '^' | '_' => {
            chars.next();
            skip_st_sequence(chars);
        }
        ' '..='/' => skip_esc_intermediate(chars),
        '@'..='~' => {
            chars.next();
        }
        _ => {}
    }
}

fn skip_csi(chars: &mut Peekable<Chars<'_>>) {
    while chars.next_if(|ch| matches!(ch, '\x20'..='\x3f')).is_some() {}
    let _ = chars.next_if(|ch| matches!(ch, '\x40'..='\x7e'));
}

fn skip_esc_intermediate(chars: &mut Peekable<Chars<'_>>) {
    while chars.next_if(|ch| matches!(ch, '\x20'..='\x2f')).is_some() {}
    let _ = chars.next_if(|ch| matches!(ch, '\x30'..='\x7e'));
}

fn skip_st_sequence(chars: &mut Peekable<Chars<'_>>) {
    while let Some(ch) = chars.next() {
        if ch == '\x07' || ch == '\u{009c}' {
            return;
        }
        if ch == '\x1b' && chars.next_if_eq(&'\\').is_some() {
            return;
        }
    }
}
