use super::*;
use crate::protocol::View;

const MAX_EXTERNAL_REFS: usize = 50;
const MAX_SOURCE_FACETS: usize = 100;
const MAX_DETAIL_PROVIDERS: usize = 32;

fn category_ok(value: &str) -> bool {
    matches!(
        value,
        "code_host" | "error_monitor" | "issue_tracker" | "other"
    )
}

fn plain_text(value: &str, max: usize, allow_empty: bool) -> bool {
    (allow_empty || !value.trim().is_empty())
        && value.chars().count() <= max
        && !value.chars().any(char::is_control)
}

fn host_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn source_badge_valid(source: &TicketSource) -> bool {
    source
        .url
        .as_deref()
        .is_none_or(|u| plain_text(u, 2048, false))
        && source
            .visibility
            .as_deref()
            .is_none_or(|v| matches!(v, "public" | "private" | "unknown"))
        && source
            .observed_at
            .as_deref()
            .is_none_or(|t| plain_text(t, 64, false))
        && source.more_count <= MAX_EXTERNAL_REFS as u32
        && (!source.update_failed || !source.external_key.is_empty())
}

pub(super) fn ticket_source_valid(source: &TicketSource) -> bool {
    source
        .provider_id
        .as_deref()
        .is_none_or(View::provider_slug_valid)
        && plain_text(&source.provider_name, 128, false)
        && category_ok(&source.category)
        && plain_text(&source.short_ref, 128, true)
        && plain_text(&source.external_key, 256, false)
        && source
            .normalized_state
            .as_deref()
            .is_none_or(|s| matches!(s, "open" | "closed" | "resolved" | "ignored" | "unknown"))
        && plain_text(&source.state_label, 128, true)
        && source_badge_valid(source)
}

pub(super) fn source_facets_valid(sources: &[SourceFacet]) -> bool {
    unique(sources.iter().map(|s| s.id.as_str()), MAX_SOURCE_FACETS)
        && sources
            .iter()
            .all(|s| View::provider_slug_valid(&s.id) && plain_text(&s.name, 128, false))
}

pub(super) fn external_refs_valid(refs: &[ExternalItemRefDto]) -> bool {
    refs.len() <= MAX_EXTERNAL_REFS && refs.iter().all(external_ref_valid)
}

fn external_ref_valid(item: &ExternalItemRefDto) -> bool {
    external_ref_identity_valid(item) && external_ref_state_valid(item)
}

fn external_ref_identity_valid(item: &ExternalItemRefDto) -> bool {
    View::provider_slug_valid(&item.provider_id)
        && plain_text(&item.provider_name, 128, false)
        && category_ok(&item.category)
        && item.host.as_deref().is_none_or(host_token)
        && plain_text(&item.external_key, 256, false)
        && plain_text(&item.short_ref, 128, true)
        && plain_text(&item.url, 2048, false)
}

fn external_ref_state_valid(item: &ExternalItemRefDto) -> bool {
    matches!(item.relation.as_str(), "imported" | "linked")
        && matches!(
            item.normalized_state.as_str(),
            "open" | "closed" | "unknown"
        )
        && plain_text(&item.state_label, 128, true)
        && plain_text(&item.observed_at, 64, false)
        && matches!(item.visibility.as_str(), "public" | "private" | "unknown")
        && item.last_receipt.as_ref().is_none_or(receipt_valid)
        && item
            .latest_activity_summary
            .as_deref()
            .is_none_or(|s| plain_text(s, 1024, true))
}

fn receipt_valid(receipt: &ExternalItemReceiptDto) -> bool {
    matches!(
        receipt.state.as_str(),
        "pending" | "applied" | "skipped" | "failed"
    ) && plain_text(&receipt.text, 1024, true)
        && plain_text(&receipt.at, 64, false)
        && receipt
            .reason_code
            .as_deref()
            .is_none_or(|c| plain_text(c, 64, false))
}

pub(super) fn detail_providers_valid(providers: &[DetailProviderDto]) -> bool {
    unique(
        providers.iter().map(|p| p.id.as_str()),
        MAX_DETAIL_PROVIDERS,
    ) && providers.iter().all(provider_valid)
}

fn provider_valid(provider: &DetailProviderDto) -> bool {
    View::provider_slug_valid(&provider.id)
        && plain_text(&provider.display_name, 128, false)
        && category_ok(&provider.category)
        && provider.host.as_ref().is_none_or(|h| {
            matches!(h.mode.as_str(), "fixed" | "configurable")
                && h.default_host.as_deref().is_none_or(host_token)
        })
        && provider.host_allowlist_templates.len() <= 32
        && provider
            .host_allowlist_templates
            .iter()
            .all(|tpl| host_token(tpl))
}
