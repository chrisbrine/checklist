use super::{
    Commitment, basic_context_token, ceiling, complete_scope, draft_target, item_ids, round_header,
    selection, target_shape,
};
use crate::engine::wire::{page_limit, selection_entries};
use crate::engine::{
    Admission, Fault, child, get, media, page, parts, require_visible, rule, staged,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(Deserialize, Serialize)]
struct Window {
    ceiling: i64,
    after: Option<i64>,
    commitment: Commitment,
    issued_at: i64,
    observed: String,
}

pub(in crate::engine) async fn preview(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    key: &ring::aead::LessSafeKey,
) -> Result<Value, Fault> {
    let round = get(db, project, media::ROUND, &args["round_id"]).await?;
    require_visible(db, &round).await?;
    let context_token = basic_context_token(db, &round, auth).await?;
    if args.get("selection_items").is_some() {
        return stage_selection(db, &round, args, auth, key, &context_token).await;
    }
    let (definition, context) = parts(db, &round).await?;
    let limit = page_limit(args).map_err(rule)?;
    let scope = json!([
        "publication-v4",
        auth.binding,
        round.id(),
        round.revision(),
        context_token,
        limit,
    ]);
    let mut window = open_window(db, &round, args, auth, key, &scope).await?;
    let header = round_header(&round, &window.observed);
    let after = after_id(db, project, &round, window.after).await?;
    let ids = item_ids(db, &round, window.ceiling, &after, limit + 1).await?;
    let has_more = ids.len() > limit;
    let items = preview_items(db, &round, (&definition, &context), &mut window, ids, limit).await?;
    let (next, selection) = if has_more {
        (json!(page::seal(key, &scope, &window)?), Value::Null)
    } else {
        (
            Value::Null,
            json!({"item_count":window.commitment.item_count,"digest":window.commitment.digest(),
                "window":page::seal(key, &complete_scope(auth, &round, &header["observed_context_token"]), window.ceiling)?}),
        )
    };
    Ok(
        json!({"round":header,"items":items,"has_more":has_more,"next_cursor":next,"selection":selection}),
    )
}

async fn stage_selection(
    db: &mut PgConnection,
    round: &crate::engine::Record,
    args: &Value,
    auth: &Admission,
    key: &ring::aead::LessSafeKey,
    context_token: &str,
) -> Result<Value, Fault> {
    let items = selection_entries(&args["selection_items"]).map_err(rule)?;
    if items
        .windows(2)
        .any(|pair| pair[0].item_id >= pair[1].item_id)
    {
        return Err(rule("INVALID_INPUT"));
    }
    let window = staged::Window::new(key, auth, round, context_token);
    let state = if let Some(cursor) = args["selection_cursor"].as_str() {
        window.open(cursor)?
    } else {
        staged::Staged::first(media::rounds::token(db, round, auth).await?)
    };
    let header = round_header(round, &state.observed);
    let staged = window.append(db, state, items).await?;
    Ok(json!({"round":header,"selection":{"staged":staged}}))
}
async fn open_window(
    db: &mut PgConnection,
    round: &crate::engine::Record,
    args: &Value,
    auth: &Admission,
    key: &ring::aead::LessSafeKey,
    scope: &Value,
) -> Result<Window, Fault> {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let window: Window = if let Some(cursor) = args["cursor"].as_str() {
        let window: Window = page::open(key, scope, cursor)?;
        if !(now - page::MAX_CURSOR_AGE..=now).contains(&window.issued_at) {
            return Err(rule("CURSOR_RESET"));
        }
        window
    } else {
        Window {
            ceiling: ceiling(db, round).await?,
            after: None,
            commitment: Commitment::new(),
            issued_at: now,
            observed: media::rounds::token(db, round, auth).await?,
        }
    };
    Ok(window)
}
async fn after_id(
    db: &mut PgConnection,
    project: &str,
    round: &crate::engine::Record,
    after: Option<i64>,
) -> Result<String, Fault> {
    let after: String = if let Some(position) = after {
        sqlx::query_scalar(
            "SELECT id::text FROM checklist.media_records
             WHERE project_id=$1 AND round_id=$2 AND family='media_item' AND storage_order=$3",
        )
        .bind(project)
        .bind(round.id())
        .bind(position)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(|| rule("CURSOR_RESET"))?
    } else {
        String::new()
    };
    Ok(after)
}
async fn preview_items(
    db: &mut PgConnection,
    round: &crate::engine::Record,
    basis: (&crate::engine::Record, &crate::engine::Record),
    window: &mut Window,
    ids: Vec<(String, i64)>,
    limit: usize,
) -> Result<Vec<Value>, Fault> {
    let (definition, context) = basis;
    let mut items = Vec::new();
    for (id, position) in ids.into_iter().take(limit) {
        let item = child(db, round, media::ITEM, &json!(id), "round_id").await?;
        let target = draft_target(db, &item).await?;
        let (_, shape) = target_shape(db, &item, &target, definition, context, true).await?;
        let selection = selection(&item, &target, &shape)?;
        if shape["publication_ready"] == true {
            window.commitment.append(&selection);
        }
        window.after = Some(position);
        items.push(json!({
            "item_id":selection.item_id,"target_id":selection.target_id,
            "expected_revision":selection.expected_revision,
            "review_basis_signature":selection.review_basis_signature,
            "publication_ready":shape["publication_ready"],"title":shape["title"]
        }));
    }
    Ok(items)
}
