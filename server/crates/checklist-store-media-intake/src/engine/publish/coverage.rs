use crate::engine::{Fault, INTAKE, Record, array, media, plans, rule};
use checklist_domain::media_intake::MAX_PAGE;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub(super) enum Coverage<'a> {
    Explicit(&'a BTreeSet<&'a str>),
    Manifest(&'a str),
}

pub(super) async fn check_intakes(
    db: &mut PgConnection,
    round: &Record,
    selection: Coverage<'_>,
) -> Result<(), Fault> {
    let mut after = String::new();
    loop {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id::text FROM checklist.media_records WHERE project_id=$1 AND family='media_intake'
             AND round_id=$2 AND id>$3 ORDER BY id LIMIT $4",
        ).bind(round.project()).bind(round.id()).bind(&after).bind(MAX_PAGE as i64)
            .fetch_all(&mut *db).await?;
        if ids.is_empty() {
            return Ok(());
        }
        for id in ids {
            let intake = media::get_record(db, round.project(), INTAKE, &id).await?;
            check_intake(db, round, &intake, &selection).await?;
            after = id;
        }
    }
}

async fn check_intake(
    db: &mut PgConnection,
    round: &Record,
    intake: &Record,
    coverage: &Coverage<'_>,
) -> Result<(), Fault> {
    if !intake.body["plan_id"].is_string()
        || intake.body["confirmed_plan_id"] != intake.body["plan_id"]
    {
        return Err(rule("MEDIA_PLAN_REQUIRED"));
    }
    for page in array(&intake.body["row_ids"]).chunks(MAX_PAGE) {
        let included = included_items(db, intake, page).await?;
        if included.is_empty() {
            continue;
        }
        match coverage {
            Coverage::Explicit(selection)
                if included.iter().any(|id| !selection.contains(id.as_str())) =>
            {
                return Err(rule("MEDIA_CAPTURE_REQUIRED"));
            }
            Coverage::Explicit(_) => {}
            Coverage::Manifest(manifest) => {
                let included: Vec<_> = included.into_iter().collect();
                check_manifest(db, round, manifest, &included).await?;
            }
        }
    }
    Ok(())
}

async fn included_items(
    db: &mut PgConnection,
    intake: &Record,
    page: &[Value],
) -> Result<BTreeSet<String>, Fault> {
    let mut included = BTreeSet::new();
    for id in page {
        let row = plans::scoped_row(db, intake, id).await?;
        if row.body["disposition"] == "skip" {
            continue;
        }
        if row.body["disposition"] != "include" || row.body["capture_state"] != "committed" {
            return Err(rule("MEDIA_CAPTURE_REQUIRED"));
        }
        included.insert(
            row.body["item_id"]
                .as_str()
                .ok_or_else(|| rule("MEDIA_CAPTURE_REQUIRED"))?
                .to_owned(),
        );
    }
    Ok(included)
}

async fn check_manifest(
    db: &mut PgConnection,
    round: &Record,
    manifest: &str,
    included: &[String],
) -> Result<(), Fault> {
    // Check each bounded page by primary key. A broad self-join can
    // scan the round's spent targets for every page.
    let found: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM unnest($3::text[]) AS selected(id)
                     CROSS JOIN LATERAL (
                         SELECT id,project_id,round_id,family,state,details
                         FROM checklist.media_records WHERE id=selected.id LIMIT 1
                     ) i
                     CROSS JOIN LATERAL (
                         SELECT project_id,round_id,family,item_id,details
                         FROM checklist.media_records WHERE id=i.details->>'draft_target_id' LIMIT 1
                     ) t
                     WHERE i.project_id=$1 AND i.round_id=$2 AND i.family='media_item'
                       AND i.state IS DISTINCT FROM 'deleting' AND i.state IS DISTINCT FROM 'deleted'
                       AND i.state IS DISTINCT FROM 'tombstone'
                       AND t.project_id=i.project_id AND t.round_id=i.round_id
                       AND t.family='media_item_target' AND t.item_id=i.id AND t.details->>'manifest_id'=$4",
    )
    .bind(round.project())
    .bind(round.id())
    .bind(included)
    .bind(manifest)
    .fetch_one(&mut *db)
    .await?;
    if found != included.len() as i64 {
        return Err(rule("MEDIA_CAPTURE_REQUIRED"));
    }
    Ok(())
}
