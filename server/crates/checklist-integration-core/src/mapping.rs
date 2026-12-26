//! Provider-neutral Draft ticket mapping hooks (`docs/external-integrations.md` §1.4, §4.2).

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{
    BugStarterFields, ExternalItem, LinkMappingConfig, MappedDraftFields, TicketKind,
    TicketPriority,
};
use crate::text::{normalize_ticket_title, parse_issue_form_sections, truncate_utf8_bytes};

const REPRODUCTION_MAX_BYTES: usize = 16_000;
const EXPECTED_MAX_BYTES: usize = 4_000;
const ACTUAL_MAX_BYTES: usize = 4_000;
const PLATFORM_MAX_BYTES: usize = 200;
const BUILD_MAX_BYTES: usize = 500;

/// Provider-neutral default implementation for `IssueSource::map_item_to_draft` (§1.4, §4.2).
pub fn default_map_item_to_draft(
    item: &ExternalItem,
    link: &LinkMappingConfig,
) -> MappedDraftFields {
    let kind = resolve_kind(item, link);
    let priority = resolve_priority(item, link);
    let sections = parse_issue_form_sections(&item.body_markdown);
    let starter_fields = extract_bug_starter_fields(&sections);
    let tags = build_tags(item, link);
    MappedDraftFields {
        title: normalize_ticket_title(&item.title),
        kind,
        priority,
        starter_fields,
        tags,
    }
}

fn resolve_kind(item: &ExternalItem, link: &LinkMappingConfig) -> TicketKind {
    item.kind_hint
        .or_else(|| find_label_override(&item.labels, &link.label_kind_overrides))
        .or_else(|| {
            item.labels
                .iter()
                .find_map(|l| match l.trim().to_ascii_lowercase().as_str() {
                    "bug" => Some(TicketKind::Bug),
                    "question" => Some(TicketKind::Question),
                    _ => None,
                })
        })
        .unwrap_or(link.default_kind)
}

fn resolve_priority(item: &ExternalItem, link: &LinkMappingConfig) -> TicketPriority {
    item.priority_hint
        .or_else(|| find_label_override(&item.labels, &link.label_priority_overrides))
        .or_else(|| {
            item.labels
                .iter()
                .find_map(|l| match l.trim().to_ascii_lowercase().as_str() {
                    "priority:urgent" => Some(TicketPriority::Urgent),
                    "priority:high" => Some(TicketPriority::High),
                    "priority:normal" => Some(TicketPriority::Normal),
                    "priority:low" => Some(TicketPriority::Low),
                    _ => None,
                })
        })
        .unwrap_or(link.default_priority)
}

fn find_label_override<V: Copy>(labels: &[String], map: &BTreeMap<String, V>) -> Option<V> {
    labels.iter().find_map(|label| {
        let lower = label.trim().to_ascii_lowercase();
        map.get(&lower)
            .or_else(|| {
                map.iter()
                    .find_map(|(k, v)| k.eq_ignore_ascii_case(&lower).then_some(v))
            })
            .copied()
    })
}

fn extract_bug_starter_fields(sections: &BTreeMap<String, String>) -> BugStarterFields {
    BugStarterFields {
        reproduction: first_section(
            sections,
            &[
                "steps to reproduce",
                "reproduction",
                "repro",
                "how to reproduce",
            ],
            REPRODUCTION_MAX_BYTES,
        ),
        expected: first_section(
            sections,
            &[
                "expected",
                "expected behavior",
                "expected behaviour",
                "expected result",
            ],
            EXPECTED_MAX_BYTES,
        ),
        actual: first_section(
            sections,
            &[
                "actual",
                "actual behavior",
                "actual behaviour",
                "actual result",
            ],
            ACTUAL_MAX_BYTES,
        ),
        platform: first_section(
            sections,
            &["platform", "os", "operating system", "environment"],
            PLATFORM_MAX_BYTES,
        ),
        build: first_section(
            sections,
            &["build", "version", "app version", "release"],
            BUILD_MAX_BYTES,
        ),
    }
}

fn first_section(
    sections: &BTreeMap<String, String>,
    keys: &[&str],
    max_bytes: usize,
) -> Option<String> {
    let raw = keys.iter().find_map(|key| sections.get(*key))?;
    let trimmed = truncate_utf8_bytes(raw.trim(), max_bytes).trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn build_tags(item: &ExternalItem, link: &LinkMappingConfig) -> Vec<String> {
    let mut tags = Vec::new();
    let mut seen = BTreeSet::new();
    let source_tag = format!("source:{}", item.provider_id);
    seen.insert(source_tag.clone());
    tags.push(source_tag);
    for extra in &link.extra_tags {
        let trimmed = extra.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            tags.push(trimmed.to_owned());
        }
    }
    tags
}
