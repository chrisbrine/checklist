use crate::{
    MediaReply, MediaScope,
    examples_manifests::{
        collect_target_candidates, load_candidates_and_current, load_predecessors,
        verify_manifests_streamed,
    },
    examples_project::{all_managed_originals_present, load_originals, project_example},
    examples_verify::{
        RootCandidate, current_target_valid, manifests_prove_candidate, prove_borrowed_loaded,
        root_eligible,
    },
    fence::{PreparedRead, open_offset},
    json_bytes,
};
use checklist_store_activity::Cursor;
use checklist_store_core::Error;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
struct PlaceRow {
    type_id: String,
    schema_valid: bool,
    metadata: Value,
}

#[derive(sqlx::FromRow)]
struct BatchRootRow {
    ord: i64,
    target_id: String,
    decision_id: String,
    proved: bool,
    target_body: Value,
    source_body: Value,
    item_body: Value,
    decision_body: Value,
    decision_created_at: String,
    dec_manifest_body: Option<Value>,
    cur_manifest_body: Option<Value>,
    schema: Option<Value>,
}

pub(crate) async fn read(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    prep: &PreparedRead<'_>,
) -> Result<MediaReply, Error> {
    let (round_id, item_id) = (scope.round_id()?, scope.item_id()?);
    let from = open_offset(&prep.fence.cursor, scope.query.get("cursor"))?;
    if from > 64 {
        return Err(Error::CursorReset);
    }
    let Some((type_id, all_candidates)) = load_window(db, scope, round_id, item_id).await? else {
        return MediaReply::json(scope, empty_page(scope), Some(prep.plain.clone()));
    };
    let window_len = all_candidates.len().min(64);
    if from > window_len {
        return Err(Error::CursorReset);
    }
    let end = (from + scope.query.limit(4)).min(window_len);
    let slice = &all_candidates[from..end];
    if slice.is_empty() {
        return MediaReply::json(scope, empty_page(scope), Some(prep.plain.clone()));
    }
    let valid = prove_batch(db, scope.project, (round_id, &type_id), from, slice).await?;
    let (data, has_more) = fit_examples_page(
        scope,
        &prep.fence.cursor,
        (from, end, window_len),
        &valid,
        scope.kind.byte_limit(scope.query),
    )?;
    let etag = if has_more {
        &prep.bucketed
    } else {
        &prep.plain
    };
    MediaReply::json(scope, data, Some(etag.clone()))
}

async fn load_window(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
    item_id: &str,
) -> Result<Option<(String, Vec<(String, String)>)>, Error> {
    let match_fields = scope.query.match_fields().unwrap_or_default();
    // Statement 1: asked round, item, schema match validation, and shown target metadata.
    let place: PlaceRow = sqlx::query_as(include_str!("sql/examples_place.sql"))
        .bind(scope.project)
        .bind(round_id)
        .bind(item_id)
        .bind(&match_fields)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    if !place.schema_valid {
        return Err(Error::InvalidInput);
    }
    let Some(match_meta) = build_match_metadata(&place.metadata, &match_fields) else {
        return Ok(None);
    };
    // Statement 2: window of at most 64 accepted candidates in other rounds of the same type.
    let all_candidates: Vec<(String, String)> =
        sqlx::query_as(include_str!("sql/examples_candidates.sql"))
            .bind(scope.project)
            .bind(round_id)
            .bind(&place.type_id)
            .bind(&match_meta)
            .fetch_all(&mut *db)
            .await?;
    Ok(Some((place.type_id, all_candidates)))
}

fn build_match_metadata(metadata: &Value, fields: &[String]) -> Option<Value> {
    let mut map = Map::new();
    for field in fields {
        let val = metadata.get(field)?;
        map.insert(field.clone(), val.clone());
    }
    Some(Value::Object(map))
}

fn empty_page(scope: &MediaScope<'_>) -> Value {
    json!({
        "schema_version": 1,
        "project_id": scope.project,
        "parent_id": scope.round,
        "rows": [],
        "has_more": false,
        "next_cursor": null
    })
}

async fn prove_batch(
    db: &mut PgConnection,
    project: &str,
    (display_round_id, display_type_id): (&str, &str),
    from: usize,
    slice: &[(String, String)],
) -> Result<Vec<(usize, Value)>, Error> {
    let roots = load_roots(
        db,
        project,
        (display_round_id, display_type_id),
        from,
        slice,
    )
    .await?;
    // Statement 4: verify all decision + current manifests (streaming pages).
    let verified_manifests = verify_manifests_streamed(db, project, &roots).await?;
    let with_cur: Vec<(&RootCandidate, Value)> = roots
        .iter()
        .filter_map(|root| Some((root, manifests_prove_candidate(root, &verified_manifests)?)))
        .collect();
    // Statement 5: candidates and current published targets by ID.
    let (candidates_map, cur_targets_map) =
        load_candidates_and_current(db, project, &with_cur).await?;
    let after_cur = filter_current_candidates(with_cur, &candidates_map, &cur_targets_map);
    // Statement 6: recursive predecessor chain (always runs for constant statement count).
    let (pred_items, pred_targets) = load_predecessors(db, project, &after_cur).await?;
    let after_borrow: Vec<_> = after_cur
        .into_iter()
        .filter(|(root, cands, _)| {
            prove_borrowed_loaded(&root.item_body, cands, &pred_items, &pred_targets)
        })
        .collect();
    // Statement 7: batched managed originals check across all candidates of surviving examples.
    let originals_map = load_originals(db, project, &after_borrow).await?;
    let mut valid = Vec::new();
    for (root, cands, winner) in after_borrow {
        if all_managed_originals_present(&root.target_id, &cands, &originals_map)
            && let Some(encoded) = project_example(project, root, winner, &originals_map)?
        {
            valid.push((root.place, encoded));
        }
    }
    Ok(valid)
}

async fn load_roots(
    db: &mut PgConnection,
    project: &str,
    (display_round_id, display_type_id): (&str, &str),
    from: usize,
    slice: &[(String, String)],
) -> Result<Vec<RootCandidate>, Error> {
    // Statement 3: target, source round, item, decision, owner proof, both manifest roots.
    let t_ids: Vec<&str> = slice.iter().map(|(t, _)| t.as_str()).collect();
    let d_ids: Vec<&str> = slice.iter().map(|(_, d)| d.as_str()).collect();
    let rows: Vec<BatchRootRow> = sqlx::query_as(include_str!("sql/examples_batch_roots.sql"))
        .bind(project)
        .bind(&t_ids)
        .bind(&d_ids)
        .fetch_all(&mut *db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| RootCandidate {
            place: from + (r.ord as usize - 1),
            target_id: r.target_id,
            decision_id: r.decision_id,
            proved: r.proved,
            target_body: r.target_body,
            source_body: r.source_body,
            item_body: r.item_body,
            decision_body: r.decision_body,
            decision_created_at: r.decision_created_at,
            dec_manifest: r.dec_manifest_body,
            cur_manifest: r.cur_manifest_body,
            schema: r.schema,
        })
        .filter(|root| root_eligible(display_round_id, display_type_id, root))
        .collect())
}

fn filter_current_candidates<'a>(
    with_cur: Vec<(&'a RootCandidate, Value)>,
    candidates_map: &'a std::collections::HashMap<String, Value>,
    cur_targets_map: &std::collections::HashMap<String, Value>,
) -> Vec<(&'a RootCandidate, Vec<&'a Value>, &'a Value)> {
    with_cur
        .into_iter()
        .filter_map(|(root, cur_mem)| {
            if !current_target_valid(root, &cur_mem, cur_targets_map) {
                return None;
            }
            let cands = collect_target_candidates(root, candidates_map)?;
            let winner = cands
                .iter()
                .copied()
                .find(|c| c["id"] == root.decision_body["winner_id"])?;
            Some((root, cands, winner))
        })
        .collect()
}

pub(crate) fn fit_examples_page(
    scope: &MediaScope<'_>,
    cursor: &Cursor<'_>,
    (from, end, window_len): (usize, usize, usize),
    valid: &[(usize, Value)],
    cap: usize,
) -> Result<(Value, bool), Error> {
    let make = |rows: &[Value], next: Option<String>| {
        json!({
            "schema_version": 1,
            "project_id": scope.project,
            "parent_id": scope.round,
            "rows": rows,
            "has_more": next.is_some(),
            "next_cursor": next
        })
    };
    if valid.is_empty() {
        let next = (end < window_len)
            .then(|| cursor.seal_stable(end as i64))
            .transpose()?;
        let has_more = next.is_some();
        return Ok((make(&[], next), has_more));
    }
    let sample = cursor.seal_stable(from as i64)?;
    let full = json_bytes(&json!({"data": make(&[], None)}))?;
    let continued = json_bytes(&json!({"data": make(&[], Some(sample))}))?;
    let fitting = count_fitting_examples(valid, end < window_len, cap, full, continued)?;
    if fitting == 0 {
        return Err(Error::ResultTooLarge);
    }
    let next_place = if fitting < valid.len() {
        valid[fitting].0
    } else {
        end
    };
    let next = (next_place < window_len)
        .then(|| cursor.seal_stable(next_place as i64))
        .transpose()?;
    let has_more = next.is_some();
    let rows: Vec<Value> = valid.iter().take(fitting).map(|(_, v)| v.clone()).collect();
    Ok((make(&rows, next), has_more))
}

fn count_fitting_examples(
    valid: &[(usize, Value)],
    more_in_window: bool,
    cap: usize,
    full: usize,
    continued: usize,
) -> Result<usize, Error> {
    let mut line_bytes = 0usize;
    let mut fitting = 0usize;
    for (idx, (_, row)) in valid.iter().enumerate() {
        line_bytes += json_bytes(row)? + usize::from(idx > 0);
        let overhead = if idx + 1 < valid.len() || more_in_window {
            continued
        } else {
            full
        };
        if line_bytes + overhead <= cap {
            fitting = idx + 1;
        } else {
            break;
        }
    }
    Ok(fitting)
}
