mod cursor;

use super::{Error, Family, Objects, Requirement, Status, checked_now};
use crate::versions::{Authority, Issuer};
use futures_util::TryStreamExt;
use ring::digest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{collections::BTreeMap, time::Duration};

const INVENTORY: &str = include_str!("inventory.sql");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lists {
    limit: Option<usize>,
    after: Option<String>,
    after_attachment_id: Option<String>,
    #[serde(default)]
    include_global: bool,
}

impl Lists {
    pub fn parse(value: Value, original_only: bool) -> Result<Self, Error> {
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
                .is_some_and(|value| value.is_empty() || value.len() > 100)
        {
            return Err(Error::InvalidInput);
        }
        Ok(list)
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
            "uncheckable" => self.uncheckable_count += 1,
            _ => unreachable!("closed observation state"),
        }
    }
}

struct Page {
    counts: Counts,
    families: BTreeMap<&'static str, Counts>,
    limit: usize,
    offset: usize,
    seen: usize,
    items: Vec<Value>,
    digest: digest::Context,
}

impl Page {
    fn observe(
        &mut self,
        requirement: &Requirement,
        state: &str,
        project: &str,
        after_id: Option<&str>,
    ) {
        self.counts.observe(state);
        self.families
            .entry(requirement.family.name())
            .or_default()
            .observe(state);
        let view = requirement.view(project, state);
        let entry = if let Some(after_id) = after_id {
            if requirement.record_id.as_str() <= after_id {
                return;
            }
            json!({"attachment_id":requirement.record_id,"task_id":requirement.task_id,
                   "revision":requirement.revision,"state":state})
        } else {
            self.digest
                .update(&serde_json::to_vec(&view).expect("serializable inventory row"));
            let mut view = view;
            if state == "uncheckable" {
                view["reason"] = json!("file_or_loss_uncheckable");
            } else if state == "settled" && requirement.family == Family::SourceCapture {
                view["capture_state"] = json!("incomplete");
            }
            view
        };
        self.seen += 1;
        if self.seen > self.offset && self.items.len() < self.limit {
            self.items.push(entry);
        }
    }
}

pub async fn census(
    objects: &Objects,
    db: &mut PgConnection,
    project: &str,
    (authority, issuer): (&Authority, &Issuer<'_>),
    list: Lists,
    key: Option<&[u8; 32]>,
) -> Result<Value, Error> {
    if list.include_global && !issuer.owner {
        return Err(Error::Forbidden);
    }
    let after_id = key
        .is_none()
        .then(|| list.after_attachment_id.as_deref().unwrap_or(""));
    let limit = list.limit.unwrap_or(100);
    let scope = cursor::Scope::new(project, authority, issuer.id, limit, list.include_global);
    let position = cursor::read(&scope, key, list.after.as_deref())?;
    let mut page = Page {
        counts: Counts::default(),
        families: Family::ALL
            .into_iter()
            .map(|family| (family.name(), Counts::default()))
            .collect(),
        limit,
        offset: position.as_ref().map_or(0, |token| token.offset),
        seen: 0,
        items: Vec::with_capacity(limit),
        digest: digest::Context::new(&digest::SHA256),
    };
    observe_rows(objects, db, project, after_id, &mut page).await?;
    let mut result = json!({"project_id":project, "checked_at":checked_now(),
        "missing_count":page.counts.missing_count, "unsettled_count":page.counts.unsettled_count,
        "uncheckable_count":page.counts.uncheckable_count});
    let more = page.seen > page.offset + page.items.len();
    if let Some(key) = key {
        let manifest = page.digest.finish();
        if position.is_some_and(|token| token.manifest.as_slice() != manifest.as_ref()) {
            return Err(Error::Rule("CURSOR_RESET"));
        }
        if list.include_global {
            // Imported historical catalogs retain their receipts in PostgreSQL.
            page.families
                .insert("historical_backup_catalog", Counts::default());
        }
        let next = more
            .then(|| {
                cursor::write(
                    &scope,
                    key,
                    page.offset + page.items.len(),
                    manifest.as_ref(),
                )
            })
            .transpose()?;
        result["families"] = json!(page.families);
        result["files"] = json!(page.items);
        result["next_after"] = json!(next);
    } else {
        result["next_after_attachment_id"] = if more {
            page.items.last().unwrap()["attachment_id"].clone()
        } else {
            Value::Null
        };
        result["attachments"] = json!(page.items);
    }
    Ok(result)
}

async fn observe_rows(
    objects: &Objects,
    db: &mut PgConnection,
    project: &str,
    after_id: Option<&str>,
    page: &mut Page,
) -> Result<(), Error> {
    let family = after_id.map(|_| Family::AttachmentOriginal.name());
    let query = inventory(project, (family, None, None, None));
    let rows = query
        .fetch(db)
        .map_ok(|value| async move {
            let requirement = Requirement::decode(value)?;
            let status =
                tokio::time::timeout(Duration::from_secs(3), requirement.status(objects, project))
                    .await
                    .unwrap_or(Status::Uncheckable);
            Ok::<_, Error>((requirement, status))
        })
        .map_err(Error::from)
        .try_buffered(8);
    futures_util::pin_mut!(rows);
    while let Some((requirement, status)) = rows.try_next().await? {
        let state = match status {
            Status::Present => continue,
            Status::Absent if after_id.is_none() && requirement.relative_path.is_none() => {
                continue;
            }
            Status::Absent if requirement.settled() => "settled",
            Status::Absent => "unsettled",
            Status::Uncheckable => "uncheckable",
        };
        page.observe(&requirement, state, project, after_id);
    }
    Ok(())
}

pub(super) fn inventory<'a>(
    project: &'a str,
    (family, record, path, authority): (
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
    ),
) -> sqlx::query::QueryScalar<'a, sqlx::Postgres, Value, sqlx::postgres::PgArguments> {
    sqlx::query_scalar(INVENTORY)
        .bind(project)
        .bind(family)
        .bind(record)
        .bind(path)
        .bind(authority)
}
