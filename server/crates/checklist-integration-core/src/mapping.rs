//! Provider-neutral Draft ticket mapping hooks (`docs/external-integrations.md` §1.4, §4.2).

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{
    BugStarterFields, ExternalItem, LinkMappingConfig, MappedDraftFields, TicketKind,
    TicketPriority,
};
use crate::text::{normalize_ticket_title, parse_issue_form_sections, truncate_utf8_bytes};

/// Provider-neutral default implementation for `IssueSource::map_item_to_draft` (§1.4, §4.2).
pub fn default_map_item_to_draft(
    item: &ExternalItem,
    link: &LinkMappingConfig,
) -> MappedDraftFields {
    let sections = parse_issue_form_sections(&item.body_markdown);
    MappedDraftFields {
        title: normalize_ticket_title(&item.title),
        kind: resolve_field(
            item.kind_hint,
            &item.labels,
            &link.label_kind_overrides,
            link.default_kind,
            |l| match l {
                "bug" => Some(TicketKind::Bug),
                "question" => Some(TicketKind::Question),
                _ => None,
            },
        ),
        priority: resolve_field(
            item.priority_hint,
            &item.labels,
            &link.label_priority_overrides,
            link.default_priority,
            |l| match l {
                "priority:urgent" => Some(TicketPriority::Urgent),
                "priority:high" => Some(TicketPriority::High),
                "priority:normal" => Some(TicketPriority::Normal),
                "priority:low" => Some(TicketPriority::Low),
                _ => None,
            },
        ),
        starter_fields: extract_bug_starter_fields(&sections),
        tags: build_tags(item, link),
    }
}

fn lookup_override<V: Copy>(label: &str, overrides: &BTreeMap<String, V>) -> Option<V> {
    let lower = label.trim().to_ascii_lowercase();
    overrides
        .get(&lower)
        .or_else(|| {
            overrides
                .iter()
                .find_map(|(k, v)| k.eq_ignore_ascii_case(&lower).then_some(v))
        })
        .copied()
}

fn resolve_field<V: Copy>(
    hint: Option<V>,
    labels: &[String],
    overrides: &BTreeMap<String, V>,
    default: V,
    builtin: fn(&str) -> Option<V>,
) -> V {
    hint.or_else(|| labels.iter().find_map(|l| lookup_override(l, overrides)))
        .or_else(|| {
            labels
                .iter()
                .find_map(|l| builtin(&l.trim().to_ascii_lowercase()))
        })
        .unwrap_or(default)
}

fn extract_bug_starter_fields(sections: &BTreeMap<String, String>) -> BugStarterFields {
    const REPRO: &[&str] = &[
        "steps to reproduce",
        "reproduction",
        "repro",
        "how to reproduce",
    ];
    const EXPECTED: &[&str] = &[
        "expected",
        "expected behavior",
        "expected behaviour",
        "expected result",
    ];
    const ACTUAL: &[&str] = &[
        "actual",
        "actual behavior",
        "actual behaviour",
        "actual result",
    ];
    const PLATFORM: &[&str] = &["platform", "os", "operating system", "environment"];
    const BUILD: &[&str] = &["build", "version", "app version", "release"];
    let pick = |keys: &[&str], max_bytes| {
        let raw = keys.iter().find_map(|k| sections.get(*k))?;
        let trimmed = truncate_utf8_bytes(raw.trim(), max_bytes).trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };
    BugStarterFields {
        reproduction: pick(REPRO, 16_000),
        expected: pick(EXPECTED, 4_000),
        actual: pick(ACTUAL, 4_000),
        platform: pick(PLATFORM, 200),
        build: pick(BUILD, 500),
    }
}

fn build_tags(item: &ExternalItem, link: &LinkMappingConfig) -> Vec<String> {
    let source = format!("source:{}", item.provider_id);
    let mut seen = BTreeSet::from([source.clone()]);
    let mut tags = vec![source];
    for extra in &link.extra_tags {
        let trimmed = extra.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            tags.push(trimmed.to_owned());
        }
    }
    tags
}
