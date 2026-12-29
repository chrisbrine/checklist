use super::*;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, RwLock};

#[derive(Deserialize, Serialize)]
pub struct TicketSource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    pub provider_name: String,
    pub category: String,
    pub short_ref: String,
    pub external_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_state: Option<String>,
    pub state_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    #[serde(default)]
    pub more_count: u32,
    #[serde(default)]
    pub update_failed: bool,
}

#[derive(Deserialize, Serialize)]
pub struct ExternalItemCountsDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub users: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactions: Option<u64>,
}

record!(ExternalItemPlannedDto {
    on_done_text: String,
    on_cancel_text: String
});

#[derive(Deserialize, Serialize)]
pub struct ExternalItemReceiptDto {
    pub state: String,
    pub text: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct ExternalItemRefDto {
    pub provider_id: String,
    pub provider_name: String,
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
    pub relation: String,
    pub normalized_state: String,
    pub state_label: String,
    pub observed_at: String,
    pub visibility: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<ExternalItemCountsDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned: Option<ExternalItemPlannedDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_receipt: Option<ExternalItemReceiptDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_activity_summary: Option<String>,
}

record!(DisplayNounDto {
    singular: String,
    plural: String
});

#[derive(Deserialize, Serialize)]
pub struct ProviderHostDto {
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_host: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct DetailProviderDto {
    pub id: String,
    pub display_name: String,
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_noun: Option<DisplayNounDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_noun: Option<DisplayNounDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<ProviderHostDto>,
    #[serde(default)]
    pub host_allowlist_templates: Vec<String>,
}

/// Provider-neutral projection metadata populated from `IntegrationProviderRegistry`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderProjectionMeta {
    pub id: String,
    pub display_name: String,
    pub category: String,
    pub item_singular: String,
    pub item_plural: String,
    pub scope_singular: String,
    pub scope_plural: String,
    pub host_mode: String,
    pub default_host: Option<String>,
    pub host_allowlist_templates: Vec<String>,
    pub supports_comment: bool,
    pub supports_close: bool,
    pub supports_reopen: bool,
    pub supports_resolve: bool,
}

pub type ProviderMetaMap = BTreeMap<String, ProviderProjectionMeta>;

fn provider_meta_store() -> &'static RwLock<Arc<ProviderMetaMap>> {
    static STORE: OnceLock<RwLock<Arc<ProviderMetaMap>>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(Arc::new(BTreeMap::new())))
}

/// Merge registered provider manifests into the process-wide projection metadata map.
pub fn register_provider_projection_meta(
    entries: impl IntoIterator<Item = ProviderProjectionMeta>,
) {
    if let Ok(mut guard) = provider_meta_store().write() {
        let map = Arc::make_mut(&mut *guard);
        for entry in entries {
            map.insert(entry.id.clone(), entry);
        }
    }
}

/// Snapshot the currently registered provider projection metadata map without cloning it.
pub fn registered_provider_meta() -> Arc<ProviderMetaMap> {
    provider_meta_store()
        .read()
        .map(|guard| Arc::clone(&*guard))
        .unwrap_or_default()
}

impl DetailProviderDto {
    pub fn from_projection_meta(meta: &ProviderProjectionMeta) -> Self {
        Self {
            id: meta.id.clone(),
            display_name: meta.display_name.clone(),
            category: meta.category.clone(),
            item_noun: Some(DisplayNounDto {
                singular: meta.item_singular.clone(),
                plural: meta.item_plural.clone(),
            }),
            scope_noun: Some(DisplayNounDto {
                singular: meta.scope_singular.clone(),
                plural: meta.scope_plural.clone(),
            }),
            host: Some(ProviderHostDto {
                mode: meta.host_mode.clone(),
                default_host: meta.default_host.clone(),
            }),
            host_allowlist_templates: meta.host_allowlist_templates.clone(),
        }
    }

    pub fn from_card_fallback(id: &str, display_name: &str, category: &str, host: &str) -> Self {
        let allowlist = if host.trim().is_empty() {
            vec!["{host}".to_owned()]
        } else {
            vec![host.to_owned()]
        };
        Self {
            id: id.to_owned(),
            display_name: if display_name.trim().is_empty() {
                id.to_owned()
            } else {
                display_name.to_owned()
            },
            category: category.to_owned(),
            item_noun: Some(DisplayNounDto {
                singular: "item".to_owned(),
                plural: "items".to_owned(),
            }),
            scope_noun: Some(DisplayNounDto {
                singular: "source".to_owned(),
                plural: "sources".to_owned(),
            }),
            host: Some(ProviderHostDto {
                mode: "configurable".to_owned(),
                default_host: None,
            }),
            host_allowlist_templates: allowlist,
        }
    }
}

/// Populate `provider_name` and `category` on a projected ticket `source` JSON object from `providers`.
pub fn enrich_ticket_source(row: &mut serde_json::Value, providers: &ProviderMetaMap) {
    let Some(obj) = row.as_object_mut() else {
        return;
    };
    let pid = obj
        .get("provider_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (name, cat) = match providers.get(&pid) {
        Some(meta) => (meta.display_name.as_str(), meta.category.as_str()),
        None => (pid.as_str(), "issue_tracker"),
    };
    obj.insert(
        "provider_name".into(),
        serde_json::Value::String(name.to_owned()),
    );
    obj.insert("category".into(), serde_json::Value::String(cat.to_owned()));
}

/// Populate `name` on a projected `SourceFacet` JSON object from `providers`.
pub fn enrich_source_facet(row: &mut serde_json::Value, providers: &ProviderMetaMap) {
    let Some(obj) = row.as_object_mut() else {
        return;
    };
    let pid = obj
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let name = providers
        .get(&pid)
        .map_or(pid.as_str(), |meta| meta.display_name.as_str());
    obj.insert("name".into(), serde_json::Value::String(name.to_owned()));
}

record!(SourceFacet {
    id: String,
    name: String,
    count: u64
});
