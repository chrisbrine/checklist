use super::{Fault, ITEM, Record, SUGGESTION, TARGET, decode, required};
use crate::reads::suggestion_state;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct LoadedPage {
    items: HashMap<String, Record>,
    targets: HashMap<String, Record>,
    tasks: HashMap<String, Value>,
    sugs: HashMap<String, Vec<Value>>,
}

type HydrateRow = (String, Value, Value, Option<Uuid>, Option<Value>);

impl LoadedPage {
    fn insert_row(&mut self, kind: &str, rec: Record, task: Option<Value>) -> Result<(), Fault> {
        let id = rec.id().to_owned();
        if kind == "item" {
            self.tasks.extend(task.map(|t| (id.clone(), t)));
            self.items.insert(id, rec);
        } else if kind == "target" {
            self.targets.insert(id, rec);
        } else {
            let iid = required(&rec.body, "item_id")?.to_owned();
            self.sugs.entry(iid).or_default().push(rec.body);
        }
        Ok(())
    }

    pub(super) async fn load(
        db: &mut PgConnection,
        round: &Record,
        refs: &[Value],
        with_sugs: bool,
    ) -> Result<Self, Fault> {
        let (mut iids, mut tids) = (BTreeSet::new(), BTreeSet::new());
        for r in refs {
            iids.insert(required(r, "id")?);
            tids.insert(required(r, "target_id")?);
        }
        let rows: Vec<HydrateRow> = sqlx::query_as(include_str!("batch_records.sql"))
            .bind(round.project())
            .bind(iids.into_iter().collect::<Vec<_>>())
            .bind(tids.into_iter().collect::<Vec<_>>())
            .bind(with_sugs)
            .bind(round.id())
            .fetch_all(&mut *db)
            .await?;
        let mut out = Self::default();
        for (kind, cols, details, payload, task) in rows {
            let fam = match kind.as_str() {
                "item" => ITEM,
                "target" => TARGET,
                _ => SUGGESTION,
            };
            let rec = decode(db, fam, (cols, details, payload)).await?;
            out.insert_row(&kind, rec, task)?;
        }
        Ok(out)
    }

    pub(super) fn resolve(&self, round: &Record, row: &Value) -> Result<(Record, Record), Fault> {
        let item = self
            .items
            .get(required(row, "id")?)
            .filter(|r| r.body["round_id"] == round.id())
            .ok_or(Error::NotFound)?
            .clone();
        let target = self
            .targets
            .get(required(row, "target_id")?)
            .filter(|r| r.body["item_id"] == item.id())
            .ok_or(Error::NotFound)?
            .clone();
        if row["_manifest_revision"].is_number()
            && (target.body["review_basis_signature"] != row["_manifest_basis"]
                || target.body["revision"] != row["_manifest_revision"])
        {
            return Err(Fault::rule("CANONICAL_RECORD_INVALID"));
        }
        Ok((item, target))
    }

    pub(super) fn task(&self, item: &Record) -> Value {
        item.body["task_id"].as_str().map_or(Value::Null, |tid| {
            self.tasks
                .get(item.id())
                .cloned()
                .unwrap_or_else(|| json!({"id": tid, "key": null}))
        })
    }

    pub(super) fn dispositions(&self, round: &Record, item: &Record, target: &Record) -> Vec<&str> {
        let sugs = self.sugs.get(item.id()).into_iter().flatten();
        sugs.filter(|s| suggestion_state(round, target, s) == (false, false))
            .filter_map(|s| s["disposition"].as_str())
            .collect()
    }
}
