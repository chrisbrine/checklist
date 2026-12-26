use super::*;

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

impl DetailProviderDto {
    fn display_name_for_id(id: &str) -> String {
        match id {
            "github" => "GitHub".to_owned(),
            "sentry" => "Sentry".to_owned(),
            "gitea" => "Gitea".to_owned(),
            other => other.to_owned(),
        }
    }

    pub fn minimal_for_id(id: &str) -> Self {
        let meta = ProviderMeta::for_id(id);
        Self {
            id: id.to_owned(),
            display_name: Self::display_name_for_id(id),
            category: meta.category.to_owned(),
            item_noun: Some(DisplayNounDto {
                singular: meta.item_singular.to_owned(),
                plural: meta.item_plural.to_owned(),
            }),
            scope_noun: Some(DisplayNounDto {
                singular: meta.scope_singular.to_owned(),
                plural: meta.scope_plural.to_owned(),
            }),
            host: Some(ProviderHostDto {
                mode: meta.host_mode.to_owned(),
                default_host: None,
            }),
            host_allowlist_templates: meta.allowlist.iter().map(|s| (*s).to_owned()).collect(),
        }
    }
}

struct ProviderMeta {
    category: &'static str,
    item_singular: &'static str,
    item_plural: &'static str,
    scope_singular: &'static str,
    scope_plural: &'static str,
    host_mode: &'static str,
    allowlist: &'static [&'static str],
}

impl ProviderMeta {
    fn for_id(id: &str) -> Self {
        match id {
            "github" => Self {
                category: "code_host",
                item_singular: "issue",
                item_plural: "issues",
                scope_singular: "repository",
                scope_plural: "repositories",
                host_mode: "fixed",
                allowlist: &["api.github.com", "github.com"],
            },
            "sentry" => Self {
                category: "error_monitor",
                item_singular: "error",
                item_plural: "errors",
                scope_singular: "project",
                scope_plural: "projects",
                host_mode: "fixed",
                allowlist: &["sentry.io", "*.sentry.io"],
            },
            "gitea" => Self {
                category: "code_host",
                item_singular: "issue",
                item_plural: "issues",
                scope_singular: "repository",
                scope_plural: "repositories",
                host_mode: "configurable",
                allowlist: &["{host}"],
            },
            _ => Self {
                category: "issue_tracker",
                item_singular: "item",
                item_plural: "items",
                scope_singular: "source",
                scope_plural: "sources",
                host_mode: "configurable",
                allowlist: &["{host}"],
            },
        }
    }
}

record!(SourceFacet {
    id: String,
    name: String,
    count: u64
});
