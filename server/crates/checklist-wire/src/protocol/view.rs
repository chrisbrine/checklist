use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Deserialize, Serialize)]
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
}

impl View {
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
