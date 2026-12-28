use crate::{decode::Scope, dto::ProjectInfo};
use checklist_wire_reads::{
    browser_selector,
    protocol::{bounded_unique, digest_valid, dto::DefaultView, id_valid, revision_valid},
};

const MAX_DISPLAY_STRINGS: usize = 64;
const MAX_DISPLAY_CHARS: usize = 256;

/// Project creation accepts up to 100 UTF-8 bytes.
pub fn symbol_valid(value: &str) -> bool {
    value.len() <= 100 && id_valid(value)
}

pub(crate) fn project_info_valid(row: &ProjectInfo, scope: &Scope) -> bool {
    project_fields_valid(row)
        && scope.includes(&row.id)
        && revision_valid(&row.revision)
        && browser_selector::decode(&row.selector).as_ref() == Some(&row.id)
        && bounded_unique(row.pinned_decisions.iter().map(|d| d.id.as_str()), 1000)
        && row.icon.as_ref().is_none_or(|icon| {
            revision_valid(&icon.version)
                && digest_valid(&icon.sha256)
                && icon.object_id.as_deref().is_none_or(id_valid)
        })
}

fn project_fields_valid(row: &ProjectInfo) -> bool {
    if let Some(view) = &row.default_view {
        return default_view_valid(view) && !has_info_fields(row);
    }
    row.key_prefix
        .as_deref()
        .is_none_or(|k| id_valid(k) && k.len() <= 12)
        && row.symbol.as_deref().is_none_or(symbol_valid)
        && optional_display_string(row.origin.as_deref())
        && optional_display_string(row.workspace_label.as_deref())
        && [&row.required_gates, &row.overrides, &row.cleanup]
            .into_iter()
            .all(display_list_valid)
}

fn has_info_fields(row: &ProjectInfo) -> bool {
    row.key_prefix.is_some()
        || row.symbol.is_some()
        || row.origin.is_some()
        || row.workspace_label.is_some()
        || row.required_gates.is_some()
        || row.overrides.is_some()
        || row.cleanup.is_some()
}

fn default_view_valid(view: &DefaultView) -> bool {
    matches!(view.group_by.as_str(), "status" | "epic" | "none")
        && matches!(
            view.order_by.as_str(),
            "manual" | "priority" | "updated_desc"
        )
}

fn optional_display_string(value: Option<&str>) -> bool {
    value.is_none_or(display_string_valid)
}

fn display_string_valid(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= MAX_DISPLAY_CHARS && !value.contains('\0')
}

fn display_list_valid(items: &Option<Vec<String>>) -> bool {
    items.as_deref().is_none_or(|list| {
        list.len() <= MAX_DISPLAY_STRINGS && list.iter().all(|s| display_string_valid(s))
    })
}
