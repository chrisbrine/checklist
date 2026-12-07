use checklist_object_operations::versions::{Error, missing::Family};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Lists {
    limit: Option<usize>,
    after: Option<String>,
    after_attachment_id: Option<String>,
    #[serde(default)]
    pub(super) include_global: bool,
}

impl Lists {
    pub(super) fn parse(value: Value, original_only: bool) -> Result<Self, Error> {
        if original_only && (value.get("after").is_some() || value.get("include_global").is_some())
            || !original_only && value.get("after_attachment_id").is_some()
        {
            return Err(Error::InvalidInput);
        }
        let list: Self = serde_json::from_value(value).map_err(|_| Error::InvalidInput)?;
        if list.limit.is_some_and(|limit| !(1..=200).contains(&limit))
            || list
                .after
                .as_ref()
                .is_some_and(|value| value.is_empty() || value.len() > 32768)
            || list
                .after_attachment_id
                .as_ref()
                .is_some_and(|value| value.is_empty() || value.len() > 512)
        {
            return Err(Error::InvalidInput);
        }
        Ok(list)
    }
}

impl Lists {
    pub(super) fn criteria(&self) -> (usize, bool, Option<&str>) {
        (
            self.limit.unwrap_or(100),
            self.include_global,
            self.after
                .as_deref()
                .or(self.after_attachment_id.as_deref()),
        )
    }
}

#[derive(Default, Serialize)]
struct Counts {
    missing_count: usize,
    unsettled_count: usize,
    uncheckable_count: usize,
}

impl Counts {
    fn observe(&mut self, state: &str) {
        match state {
            "settled" => self.missing_count += 1,
            "unsettled" => {
                self.missing_count += 1;
                self.unsettled_count += 1;
            }
            _ => self.uncheckable_count += 1,
        }
    }
}

pub(super) fn report(
    project: &str,
    original: bool,
    include_global: bool,
    (items, resume, examined): (Vec<Value>, Option<String>, usize),
) -> Value {
    let mut total = Counts::default();
    let mut families: BTreeMap<&str, Counts> = Family::PROJECT
        .into_iter()
        .map(|family| (family.name(), Counts::default()))
        .collect();
    if include_global {
        families.insert(Family::HistoricalBackupCatalog.name(), Counts::default());
    }
    let items: Vec<_> = items
        .into_iter()
        .map(|item| {
            let state = item["state"].as_str().expect("census issue state");
            let family = item["family"].as_str().expect("census issue family");
            total.observe(state);
            families
                .get_mut(family)
                .expect("known census family")
                .observe(state);
            render(item, original)
        })
        .collect();
    let mut result = json!({"project_id":project,"checked_at":checklist_object_operations::versions::missing::checked_now(),
        "totals_scope":"examined_range","examined_count":examined,
        "missing_count":total.missing_count,"unsettled_count":total.unsettled_count,
        "uncheckable_count":total.uncheckable_count});
    if original {
        result["attachments"] = json!(items);
        result["next_after_attachment_id"] = json!(resume);
    } else {
        result["families"] = json!(families);
        result["files"] = json!(items);
        result["next_after"] = json!(resume);
    }
    result
}

fn render(mut item: Value, original: bool) -> Value {
    if original {
        return json!({"attachment_id":item["record_id"],"task_id":item["task_id"],
                      "revision":item["revision"],"state":item["state"]});
    }
    if item["state"] == "uncheckable" {
        item["reason"] = json!("file_or_loss_uncheckable");
    } else if item["state"] == "settled" && item["family"] == "source_capture" {
        item["capture_state"] = json!("incomplete");
    }
    item
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_originals_report_labels_each_examined_range() {
        let empty = report(
            "synthetic",
            true,
            false,
            (Vec::new(), Some("last-checked".into()), 48),
        );
        assert_eq!(empty["next_after_attachment_id"], "last-checked");
        assert_eq!(empty["attachments"], json!([]));
        assert_eq!(empty["missing_count"], 0);
        assert_eq!(empty["totals_scope"], "examined_range");
        assert_eq!(empty["examined_count"], 48);

        for (id, state, next, unsettled) in [
            ("first", "unsettled", Some("first".into()), 1),
            ("second", "settled", None, 0),
        ] {
            let items = vec![json!({"family":"attachment_original","state":state,"record_id":id})];
            let page = report("synthetic", true, false, (items, next, 1));
            assert_eq!(page["attachments"][0]["attachment_id"], id);
            assert_eq!(page["totals_scope"], "examined_range");
            assert_eq!(page["examined_count"], 1);
            assert_eq!(page["missing_count"], 1);
            assert_eq!(page["unsettled_count"], unsettled);
        }
    }

    #[test]
    fn missing_storage_report_labels_project_and_family_counts_for_the_same_range() {
        let items = vec![
            json!({"family":"attachment_original","state":"unsettled"}),
            json!({"family":"source_capture","state":"settled"}),
            json!({"family":"attachment_preview","state":"uncheckable"}),
        ];
        let project = report("synthetic", false, false, (items.clone(), None, 48));
        let storage = report(
            "synthetic",
            false,
            true,
            (items, Some("sealed-position".into()), 48),
        );
        assert_eq!(storage["next_after"], "sealed-position");
        assert_eq!(storage["totals_scope"], "examined_range");
        assert_eq!(storage["examined_count"], 48);
        assert_eq!(
            (
                &storage["missing_count"],
                &storage["unsettled_count"],
                &storage["uncheckable_count"]
            ),
            (&json!(2), &json!(1), &json!(1))
        );
        assert_eq!(project["totals_scope"], storage["totals_scope"]);
        assert_eq!(project["missing_count"], storage["missing_count"]);
        assert!(
            project["families"]
                .get("historical_backup_catalog")
                .is_none()
        );
        assert_eq!(
            storage["families"]["attachment_original"]["unsettled_count"],
            1
        );
        assert_eq!(storage["families"]["source_capture"]["missing_count"], 1);
        assert_eq!(
            storage["families"]["attachment_preview"]["uncheckable_count"],
            1
        );
        assert_eq!(
            storage["families"]["historical_backup_catalog"]["missing_count"],
            0
        );
        assert_eq!(storage["files"][1]["capture_state"], "incomplete");
        assert_eq!(storage["files"][2]["reason"], "file_or_loss_uncheckable");
    }

    #[test]
    fn missing_storage_report_counts_global_issues_with_null_project() {
        let files: Vec<_> = ["settled", "unsettled", "uncheckable"]
            .map(|state| {
                json!({"family":"historical_backup_catalog", "record_id":state,
                       "project_id":null, "state":state})
            })
            .into();
        let page = report("synthetic", false, true, (files, Some("next".into()), 48));
        let counts = &page["families"]["historical_backup_catalog"];
        assert_eq!(page["totals_scope"], "examined_range");
        assert_eq!(page["examined_count"], 48);
        assert_eq!(page["next_after"], "next");
        for (field, expected) in [
            ("missing_count", 2),
            ("unsettled_count", 1),
            ("uncheckable_count", 1),
        ] {
            assert_eq!(counts[field], expected);
            assert_eq!(page[field], expected);
        }
        assert!(
            page["files"]
                .as_array()
                .unwrap()
                .iter()
                .all(|issue| issue["project_id"].is_null())
        );
    }

    #[test]
    fn missing_lists_keep_the_global_flag_on_the_storage_route() {
        let global = json!({"include_global":true,"limit":2});
        assert!(Lists::parse(global.clone(), true).is_err());
        let list = Lists::parse(global, false).unwrap();
        assert_eq!(list.criteria(), (2, true, None));
        let list = Lists::parse(json!({"after_attachment_id":"original","limit":1}), true).unwrap();
        assert_eq!(list.criteria(), (1, false, Some("original")));
    }
}
