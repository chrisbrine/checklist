//! Text slot projection and escape-aware JSON byte budgeting (CL-893).

use crate::{items_hydrate::{LayoutInfo, clone_reference}, truncate_chars};
use checklist_domain::protocol::dto::MediaText;
use serde_json::Value;

pub(crate) const PAGE_TEXT_CHARS: usize = 2048;
const SINGLE_TEXT_BYTES: usize = 256 * 1024;
const DETAIL_TOTAL_TEXT_BYTES: usize = 3 * 1024 * 1024;

pub(crate) fn project_texts(
    candidates: &[Value],
    layout: &LayoutInfo,
    max_chars: Option<usize>,
) -> Vec<MediaText> {
    let multi = candidates.len() > 1;
    let mut out = Vec::new();
    for (c_idx, cand) in candidates.iter().enumerate() {
        let candidate = multi.then_some((c_idx + 1) as u32);
        append_candidate_texts(&cand["body"], candidate, layout, max_chars, &mut out);
        if out.len() >= 64 {
            break;
        }
    }
    if max_chars.is_none() {
        cap_total_texts(&mut out, DETAIL_TOTAL_TEXT_BYTES);
    }
    out
}

fn append_candidate_texts(
    body: &Value,
    candidate: Option<u32>,
    layout: &LayoutInfo,
    max_chars: Option<usize>,
    out: &mut Vec<MediaText>,
) {
    for slot in body["slots"].as_array().into_iter().flatten() {
        if out.len() >= 64 {
            break;
        }
        let Some(raw) = slot["text"].as_str() else {
            continue;
        };
        let slot_id = slot["slot_id"].as_str().unwrap_or_default();
        let (text, truncated) = clip_slot_text(raw, max_chars);
        out.push(MediaText {
            candidate,
            reference: layout.reference_slots.get(slot_id).map(clone_reference),
            label: layout.label(slot_id),
            text,
            truncated,
            size: raw.len().to_string(),
        });
    }
}

fn clip_slot_text(raw: &str, max_chars: Option<usize>) -> (String, bool) {
    match max_chars {
        Some(cap) => truncate_chars(raw, cap),
        None if raw.len() > SINGLE_TEXT_BYTES => {
            let cut = floor_char_boundary(raw, SINGLE_TEXT_BYTES);
            (raw[..cut].to_owned(), true)
        }
        None => (raw.to_owned(), false),
    }
}

pub(crate) fn total_text_json_bytes(texts: &[MediaText]) -> usize {
    texts.iter().map(|t| json_str_bytes(&t.text)).sum()
}

pub(crate) fn cap_total_texts(texts: &mut [MediaText], max_json_bytes: usize) {
    let mut total = total_text_json_bytes(texts);
    while total > max_json_bytes {
        let Some((idx, len)) = texts
            .iter()
            .enumerate()
            .map(|(i, t)| (i, json_str_bytes(&t.text)))
            .max_by_key(|(_, l)| *l)
            .filter(|(_, l)| *l > 2)
        else {
            break;
        };
        let excess = total - max_json_bytes;
        let target = len.saturating_sub(excess.max(len / 4).max(1)).max(2);
        let cut = floor_json_bytes(&texts[idx].text, target);
        let new_len = json_str_bytes(&texts[idx].text[..cut]);
        let removed = len.saturating_sub(new_len);
        texts[idx].text.truncate(cut);
        texts[idx].truncated = true;
        total -= removed;
        if removed == 0 {
            break;
        }
    }
}

pub(crate) fn json_str_bytes(text: &str) -> usize {
    2 + text.bytes().map(json_byte_cost).sum::<usize>()
}

fn json_byte_cost(byte: u8) -> usize {
    match byte {
        b'"' | b'\\' | b'\x08' | b'\x0c' | b'\n' | b'\r' | b'\t' => 2,
        0x00..=0x1f => 6,
        _ => 1,
    }
}

fn floor_json_bytes(text: &str, max_json_bytes: usize) -> usize {
    let mut used = 2usize;
    let mut last_ok = 0usize;
    for (idx, ch) in text.char_indices() {
        let cost: usize = ch
            .encode_utf8(&mut [0; 4])
            .bytes()
            .map(json_byte_cost)
            .sum();
        if used + cost > max_json_bytes {
            break;
        }
        used += cost;
        last_ok = idx + ch.len_utf8();
    }
    last_ok
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_str_bytes_matches_serde_json_for_all_ascii_and_multibyte() {
        let mut sample = String::new();
        for b in 0u8..=127 {
            sample.push(b as char);
        }
        sample.push_str("é日本語🚀\n\r\t\"\\\x00\x01\x1f");
        assert_eq!(
            json_str_bytes(&sample),
            serde_json::to_vec(&sample).unwrap().len()
        );
        let cut = floor_json_bytes(&sample, 40);
        assert!(sample.is_char_boundary(cut));
        assert!(serde_json::to_vec(&sample[..cut]).unwrap().len() <= 40);
    }
}
