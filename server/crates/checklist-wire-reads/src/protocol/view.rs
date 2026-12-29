use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub surface: String,
    pub status_filter: String,
    pub tag_filter: String,
    pub group_by: String,
    pub order_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned_assignee: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_assignee: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epic_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub triage_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_state: Option<String>,
}

/// Optional source provider and external state filter for `task_list` and browser `View` (`CL-755`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceFilter {
    pub source_provider: Option<String>,
    pub external_state: Option<String>,
}

impl SourceFilter {
    pub fn is_active(&self) -> bool {
        self.provider_arg().is_some() || self.state_arg().is_some()
    }

    pub fn is_valid(&self) -> bool {
        self.source_provider
            .as_deref()
            .is_none_or(|p| matches!(p, "all" | "none") || View::provider_slug_valid(p))
            && self
                .external_state
                .as_deref()
                .is_none_or(|s| s == "all" || View::external_state_valid(s))
    }

    pub fn provider_arg(&self) -> Option<&str> {
        self.source_provider.as_deref().filter(|v| *v != "all")
    }

    pub fn state_arg(&self) -> Option<&str> {
        self.external_state.as_deref().filter(|v| *v != "all")
    }
}

/// Sanitized `task_list` arguments separated from CL-755 source filters and `"source"` field selection.
#[derive(Clone, Debug)]
pub struct PreparedTicketArgs {
    pub forwarded: Value,
    pub filter: SourceFilter,
    pub want_source: bool,
    pub skip_facets: bool,
    pub owner_view: bool,
}

impl PreparedTicketArgs {
    pub fn parse(args: &Value) -> Option<Self> {
        let mut forwarded = args.clone();
        let obj = forwarded.as_object_mut()?;
        let top_provider = take_opt_str(obj, "source_provider")?;
        let top_state = take_opt_str(obj, "external_state")?;
        let view_obj = obj.get("view").and_then(Value::as_object);
        let owner_view = view_obj.is_some();
        let view_provider = view_obj
            .and_then(|v| v.get("source_provider"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let view_state = view_obj
            .and_then(|v| v.get("external_state"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let filter = SourceFilter {
            source_provider: top_provider.or(view_provider),
            external_state: top_state.or(view_state),
        };
        if !filter.is_valid() {
            return None;
        }
        let want_source = strip_source_field(obj);
        let skip_facets = obj.get("cursor").and_then(Value::as_str).is_some()
            || obj.get("ids").is_some_and(|v| !v.is_null())
            || obj.get("facets").and_then(Value::as_str) == Some("none");
        Some(Self {
            forwarded,
            filter,
            want_source,
            skip_facets,
            owner_view,
        })
    }

    pub fn source_window_query(
        &self,
        epic_id: Option<&str>,
        triage_id: Option<&str>,
        keys: Option<&[String]>,
    ) -> Value {
        let view: Option<View> = self
            .forwarded
            .get("view")
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let text = self.forwarded["text"].as_str().unwrap_or_default();
        let text = if self.owner_view { text.trim() } else { text };
        let mut q = match view.as_ref() {
            Some(v) => view_query_input(v, text),
            None => json!({
                "surface": "tickets", "text": text,
                "archived": self.forwarded["archived"].as_bool().unwrap_or(false),
                "status_ids": self.forwarded.get("status_ids").cloned().unwrap_or_else(|| json!([])),
                "status_filter": "all", "tag_filter": "all", "group_by": "none", "order_by": "manual",
                "view_tags": [], "tag_mode": "any", "planned": "all", "actual": "all",
                "view_epic": "all", "view_triage": "all",
            }),
        };
        q["source_provider"] = json!(self.filter.provider_arg());
        q["external_state"] = json!(self.filter.state_arg());
        if let Some(id) = epic_id {
            q["epic_id"] = json!(id);
        }
        if let Some(id) = triage_id {
            q["triage_id"] = json!(id);
        }
        if let Some(ks) = keys {
            q["keys"] = json!(ks);
        }
        q
    }
}

fn take_opt_str(obj: &mut serde_json::Map<String, Value>, key: &str) -> Option<Option<String>> {
    match obj.remove(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s)),
        Some(_) => None,
    }
}

fn strip_source_field(obj: &mut serde_json::Map<String, Value>) -> bool {
    let Some(Value::Array(fields)) = obj.get_mut("fields") else {
        return true;
    };
    if fields.is_empty() {
        return true;
    }
    let before = fields.len();
    fields.retain(|v| v.as_str() != Some("source"));
    let had_source = fields.len() != before;
    if had_source && fields.is_empty() {
        fields.push(Value::String("id".into()));
    }
    had_source
}

pub fn view_query_input(view: &View, text: &str) -> Value {
    json!({
        "surface": view.surface,
        "text": text,
        "archived": false,
        "status_ids": [],
        "status_filter": view.status_filter,
        "tag_filter": view.tag_filter,
        "group_by": view.group_by,
        "order_by": view.order_by,
        "view_tags": view.tag_ids.as_deref().unwrap_or(&[]),
        "tag_mode": view.tag_mode.as_deref().unwrap_or("any"),
        "planned": view.planned_assignee.as_deref().unwrap_or("all"),
        "actual": view.actual_assignee.as_deref().unwrap_or("all"),
        "view_epic": view.epic_id.as_deref().unwrap_or("all"),
        "view_triage": view.triage_id.as_deref().unwrap_or("all"),
        "source_provider": view.source_provider,
        "external_state": view.external_state,
    })
}

pub fn like_pattern(text: &str) -> String {
    let mut out = String::from("%");
    for ch in text.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

impl View {
    pub fn default_tickets() -> Self {
        Self {
            surface: "tickets".into(),
            status_filter: "all".into(),
            tag_filter: "all".into(),
            group_by: "status".into(),
            order_by: "manual".into(),
            tag_ids: None,
            tag_mode: None,
            planned_assignee: None,
            actual_assignee: None,
            epic_id: None,
            triage_id: None,
            source_provider: None,
            external_state: None,
        }
    }

    pub fn provider_slug_valid(value: &str) -> bool {
        let bytes = value.as_bytes();
        (1..=64).contains(&bytes.len())
            && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
            && bytes[1..]
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    }

    fn external_state_valid(value: &str) -> bool {
        matches!(value, "open" | "closed" | "update_failed")
    }

    pub fn valid(&self) -> bool {
        matches!(
            self.surface.as_str(),
            "tickets" | "overview" | "archived" | "trash"
        ) && matches!(self.group_by.as_str(), "status" | "epic" | "none")
            && matches!(
                self.order_by.as_str(),
                "manual" | "priority" | "updated_desc"
            )
            && self.status_filter.len() <= 4000
            && self.tag_filter.len() <= 4000
            && self.facets_valid()
    }

    fn facets_valid(&self) -> bool {
        self.tag_mode
            .as_deref()
            .is_none_or(|m| matches!(m, "any" | "all" | "none"))
            && self
                .source_provider
                .as_deref()
                .is_none_or(Self::provider_slug_valid)
            && self
                .external_state
                .as_deref()
                .is_none_or(Self::external_state_valid)
            && [
                &self.planned_assignee,
                &self.actual_assignee,
                &self.epic_id,
                &self.triage_id,
            ]
            .into_iter()
            .flatten()
            .all(|value| facet_valid(value))
            && self.tag_ids.as_ref().is_none_or(|ids| {
                ids.len() <= 100
                    && ids.iter().collect::<HashSet<_>>().len() == ids.len()
                    && ids.iter().all(|value| facet_valid(value))
            })
    }
}

fn facet_valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= 4000 && !value.contains('\0')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::dto::{Change, Projection};

    #[test]
    fn integration_projection_and_view_source_filters_validate() {
        let install = Change {
            project_id: String::new(),
            projection: Projection::Integration,
            projections: vec![],
            tickets: vec![],
        };
        assert!(install.valid());
        let bad_install = Change {
            project_id: String::new(),
            projection: Projection::Tickets,
            projections: vec![],
            tickets: vec![],
        };
        assert!(!bad_install.valid());
        let mut view = View::default_tickets();
        view.source_provider = Some("github".into());
        view.external_state = Some("update_failed".into());
        assert!(view.valid());
        view.source_provider = Some("none".into());
        assert!(view.valid());
        view.source_provider = Some("Bad Upper".into());
        assert!(!view.valid());
        view.source_provider = Some("github".into());
        view.external_state = Some("bogus".into());
        assert!(!view.valid());
    }
}
