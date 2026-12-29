use crate::{
    MediaReply, MediaScope, build_media_task, clip_chars,
    fence::PreparedRead,
    items_advice::{project_advice, project_decision},
    items_counts::FilterArgs,
    items_files::{ItemFiles, ItemFilesInput, load_files_batch},
    items_hydrate::{LayoutInfo, PAGE_TEXT_CHARS, dismissed_set, hint_text, project_texts},
    value_to_media_value,
};
use checklist_domain::protocol::{
    MediaView,
    dto::{MediaCounts, MediaGroup, MediaItem, MediaMark},
};
use checklist_store_core::Error;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

#[derive(sqlx::FromRow)]
struct ItemsListRow {
    schema_valid: bool,
    same_as_found: bool,
    round_title: String,
    schema: Value,
    dismissed: Value,
    counts_json: Value,
    marks_json: Value,
    rows_json: Value,
}

#[derive(sqlx::FromRow)]
struct ReviewBatchRow {
    target_body: Value,
    candidates_json: Value,
    suggestions_json: Value,
    decision_body: Option<Value>,
    decision_created_at: Option<String>,
}

#[derive(Deserialize)]
struct PageStub {
    list_pos: i64,
    id: String,
    revision: String,
    target_id: String,
    published: bool,
    ready: bool,
    metadata: Value,
    title: String,
    item_order: i64,
    disposition: String,
    g0_count: i64,
    g1_count: i64,
    decision_id: Option<String>,
    task_id: Option<String>,
    task_key: Option<String>,
    task_title: Option<String>,
    task_status_name: Option<String>,
}

pub(crate) async fn read_page(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
    prep: &PreparedRead<'_>,
) -> Result<MediaReply, Error> {
    let (after_pos, limit) = prep.items_window(scope)?;
    let view = scope.query.media_filter().unwrap_or_default();
    let args = FilterArgs::from_view(&view);
    let mut list = fetch_items_list(db, scope, round_id, &args, (limit + 1, after_pos)).await?;
    validate_list(&list)?;
    let stubs: Vec<PageStub> =
        serde_json::from_value(list.rows_json.take()).map_err(|_| Error::Conflict)?;
    let keys: Vec<Vec<u8>> = stubs
        .iter()
        .map(|s| serde_json::to_vec(&(s.list_pos, &s.id)).map_err(|_| Error::Conflict))
        .collect::<Result<_, _>>()?;
    let hydrated = hydrate_page(db, scope, round_id, &view, &list, stubs).await?;
    let meta = build_page_meta(&list)?;
    prep.finish_keyset_page(scope, limit, &hydrated, &keys, &meta)
}

fn validate_list(list: &ItemsListRow) -> Result<(), Error> {
    if !list.schema_valid {
        return Err(Error::InvalidInput);
    }
    if !list.same_as_found {
        return Err(Error::NotFound);
    }
    Ok(())
}

fn build_page_meta(list: &ItemsListRow) -> Result<Value, Error> {
    let counts: MediaCounts =
        serde_json::from_value(list.counts_json.clone()).map_err(|_| Error::Conflict)?;
    let marks: Vec<MediaMark> =
        serde_json::from_value(list.marks_json.clone()).map_err(|_| Error::Conflict)?;
    Ok(json!({"counts": counts, "marks": marks}))
}

async fn fetch_items_list(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
    args: &FilterArgs,
    (fetch_limit, after_pos): (usize, i64),
) -> Result<ItemsListRow, Error> {
    let base = args.bind_base(
        sqlx::query_as(concat!(
            include_str!("sql/items_base.sql"),
            include_str!("sql/items_list.sql"),
        )),
        scope.project,
        round_id,
    );
    base.bind(&args.g0)
        .bind(&args.g1)
        .bind(&args.sorts[0].0)
        .bind(&args.sorts[0].1)
        .bind(&args.sorts[0].2)
        .bind(&args.sorts[1].0)
        .bind(&args.sorts[1].1)
        .bind(&args.sorts[1].2)
        .bind(&args.sorts[2].0)
        .bind(&args.sorts[2].1)
        .bind(&args.sorts[2].2)
        .bind(fetch_limit as i64)
        .bind(after_pos)
        .bind(scope.can_read_tickets)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)
}

async fn hydrate_page(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
    view: &MediaView,
    list: &ItemsListRow,
    stubs: Vec<PageStub>,
) -> Result<Vec<Value>, Error> {
    let item_ids: Vec<&str> = stubs.iter().map(|s| s.id.as_str()).collect();
    let target_ids: Vec<&str> = stubs.iter().map(|s| s.target_id.as_str()).collect();
    let dec_ids: Vec<Option<&str>> = stubs.iter().map(|s| s.decision_id.as_deref()).collect();
    let reviews: Vec<ReviewBatchRow> = sqlx::query_as(include_str!("sql/items_review.sql"))
        .bind(scope.project)
        .bind(round_id)
        .bind(&item_ids)
        .bind(&target_ids)
        .bind(&dec_ids)
        .fetch_all(&mut *db)
        .await?;
    if reviews.len() != stubs.len() {
        return Err(Error::Conflict);
    }
    let layout = LayoutInfo::from_schema(&list.schema);
    let cand_arrays: Vec<Vec<Value>> = reviews
        .iter()
        .map(|r| r.candidates_json.as_array().cloned().unwrap_or_default())
        .collect();
    let file_inputs: Vec<ItemFilesInput<'_>> = stubs
        .iter()
        .zip(&reviews)
        .zip(&cand_arrays)
        .map(|((stub, rev), cands)| ItemFilesInput {
            target_id: &stub.target_id,
            target_body: &rev.target_body,
            candidates: cands,
        })
        .collect();
    let files = load_files_batch(db, scope.project, &layout, &file_inputs).await?;
    let dismissed = dismissed_set(&list.dismissed);

    let mut out = Vec::with_capacity(stubs.len());
    for (((stub, rev), cands), item_files) in
        stubs.into_iter().zip(reviews).zip(cand_arrays).zip(files)
    {
        let item = build_page_item(
            scope.project,
            round_id,
            &list.round_title,
            (&layout, view, &dismissed),
            (stub, rev, &cands, item_files),
        );
        out.push(serde_json::to_value(item).map_err(|_| Error::Conflict)?);
    }
    Ok(out)
}

fn build_page_item(
    project: &str,
    round_id: &str,
    round_title: &str,
    (layout, view, dismissed): (&LayoutInfo, &MediaView, &BTreeSet<String>),
    (stub, rev, cands, files): (PageStub, ReviewBatchRow, &[Value], ItemFiles),
) -> MediaItem {
    let sugs = rev
        .suggestions_json
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let adv = project_advice(
        round_title,
        &stub.target_id,
        layout,
        &rev.target_body,
        sugs,
        dismissed,
    );
    let decision = project_decision(
        rev.decision_body.as_ref(),
        rev.decision_created_at.as_deref(),
        &rev.target_body,
        stub.published,
    );
    let group_path = build_group_path(&stub.metadata, &view.group_by, stub.g0_count, stub.g1_count);
    MediaItem {
        id: stub.id,
        project_id: project.to_owned(),
        round_id: round_id.to_owned(),
        revision: stub.revision,
        target_id: Some(stub.target_id),
        title: clip_chars(&stub.title, 512),
        order: stub.item_order.to_string(),
        disposition: stub.disposition,
        published: stub.published,
        ready: stub.ready,
        metadata: layout.metadata_facts(&stub.metadata, Some(&view.columns)),
        group_path,
        hint: hint_text(&stub.metadata),
        task: build_media_task(
            stub.task_id,
            stub.task_key,
            stub.task_title,
            stub.task_status_name,
        ),
        review: adv.review,
        advice_count: adv.advice_count,
        advised_candidates: adv.advised_candidates,
        originals: files.originals,
        missing: files.missing,
        texts: project_texts(cands, layout, Some(PAGE_TEXT_CHARS)),
        decision,
    }
}

fn build_group_path(
    metadata: &Value,
    group_by: &[String],
    g0_count: i64,
    g1_count: i64,
) -> Vec<MediaGroup> {
    let counts = [g0_count, g1_count];
    group_by
        .iter()
        .take(2)
        .enumerate()
        .map(|(idx, field_id)| MediaGroup {
            field_id: field_id.clone(),
            value: metadata.get(field_id).and_then(value_to_media_value),
            item_count: counts[idx].to_string(),
        })
        .collect()
}
