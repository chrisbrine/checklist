use super::*;
use checklist_store_ticket_browser::sources::{
    SourceWindowOutput, SourceWindowRequest, load_sources_facet, load_sources_many, run_source_window,
};
use checklist_domain::{identity::Digest, protocol::PreparedTicketArgs};
use checklist_store_project_service::projects::ticket_page::{KeyedUnit, TicketCursor};
use checklist_store_projects::keys::{KeyKind, resolve_in_projects};
use std::collections::{BTreeMap, HashMap};

type WindowRow = (KeyedUnit, Option<String>);
type ReplySpec<'a> = (&'a SourceWindowOutput, &'a [WindowRow], Vec<Value>, bool, bool, Option<String>, Option<String>);

pub(super) async fn read_tickets(db: &mut sqlx::PgConnection, project: Option<&str>, args: &Value, state: &ReadState<'_>) -> Result<(Value, String), ReadError> {
    let prep = PreparedTicketArgs::parse(args).ok_or(Error::InvalidInput)?;
    let scope_ids = resolve_scope_ids(db, project, prep.owner_view, state).await?;
    let scope_refs: Vec<&str> = scope_ids.iter().map(String::as_str).collect();
    if !prep.filter.is_active() {
        let (mut page, content) = projects::ticket_page::page(db, project, &prep.forwarded, state).await?;
        if page.get("_http_ticket_etag").is_some() { return Ok((page, content)); }
        if prep.want_source { hydrate_page_sources(db, project, &mut page).await?; }
        if !prep.skip_facets { attach_sources_facet(db, &scope_refs, prep.owner_view, &mut page).await?; }
        return Ok((page, content));
    }
    read_filtered_tickets(db, project, &scope_refs, &prep, state).await
}

async fn read_filtered_tickets(db: &mut sqlx::PgConnection, project: Option<&str>, scope_refs: &[&str], prep: &PreparedTicketArgs, state: &ReadState<'_>) -> Result<(Value, String), ReadError> {
    if prep.owner_view && !state.owner { return Err(Error::Unauthorized.into()); }
    let (binding, out, rows, edges) = run_filtered_page(db, scope_refs, prep, state).await?;
    let (tasks, compact) = if rows.is_empty() && !prep.owner_view {
        let compact =
            projects::ticket_page::empty_page_is_compact(db, scope_refs, &prep.forwarded, state)
                .await?;
        (Vec::new(), compact)
    } else {
        hydrate_filtered_tasks(db, &rows, prep, state).await?
    };
    let (more, next, prev) = edges;
    let mut page = build_filtered_reply(db, project, prep, state, (&out, &rows, tasks, compact, more, next, prev)).await?;
    if !prep.skip_facets { attach_sources_facet(db, scope_refs, prep.owner_view, &mut page).await?; }
    Ok((page, binding))
}

type PageEdges = (bool, Option<String>, Option<String>);

async fn run_filtered_page(
    db: &mut sqlx::PgConnection, scope_refs: &[&str], prep: &PreparedTicketArgs, state: &ReadState<'_>,
) -> Result<(String, SourceWindowOutput, Vec<WindowRow>, PageEdges), ReadError> {
    let query_input = build_filtered_query(db, scope_refs, prep).await?;
    let now: i64 = sqlx::query_scalar("SELECT extract(epoch from statement_timestamp())::bigint").fetch_one(&mut *db).await?;
    let binding = Digest::canonical(&(&state.binding, scope_refs, &query_input)).map_err(Error::from)?.to_string();
    let (cursor, backward) = open_filtered_cursor(prep, &binding, now, state.key)?;
    let limit = prep.forwarded["limit"].as_i64().unwrap_or(200).clamp(1, 200);
    let out = query_filtered_window(db, scope_refs, prep, query_input, cursor.as_ref(), limit).await?;
    let (rows, has_extra) = slice_window_rows(&out.window, limit as usize, backward)?;
    let edges = seal_edges(&rows, &binding, (now, cursor.is_some()), (has_extra, backward), state.key)?;
    Ok((binding, out, rows, edges))
}

fn open_filtered_cursor(prep: &PreparedTicketArgs, binding: &str, now: i64, key: &[u8]) -> Result<(Option<TicketCursor>, bool), Error> {
    let cursor = prep.forwarded["cursor"].as_str().map(|tok| TicketCursor::open(tok, binding, now, key)).transpose()?;
    let backward = cursor.as_ref().and_then(|c| serde_json::to_value(c).ok()).is_some_and(|v| v["backward"] == true);
    Ok((cursor, backward))
}

async fn query_filtered_window(
    db: &mut sqlx::PgConnection, scope_refs: &[&str], prep: &PreparedTicketArgs,
    query_input: Value, cursor: Option<&TicketCursor>, limit: i64,
) -> Result<SourceWindowOutput, Error> {
    let text = query_input["text"].as_str().unwrap_or_default().to_owned();
    let include_triages = prep.owner_view && matches!(query_input["surface"].as_str(), Some("tickets" | "archived"));
    let req = SourceWindowRequest {
        ids: scope_refs, query_input, text: &text, locale: prep.forwarded["locale"].as_str().unwrap_or("en-US"),
        owner_view: prep.owner_view, include_triages, cursor, limit: limit + 1,
    };
    run_source_window(db, req).await
}

fn slice_window_rows(window: &Value, limit: usize, backward: bool) -> Result<(Vec<WindowRow>, bool), Error> {
    let mut rows = parse_window_rows(window)?;
    let has_extra = rows.len() > limit;
    rows.truncate(limit);
    if backward { rows.reverse(); }
    Ok((rows, has_extra))
}

async fn resolve_scope_ids(db: &mut sqlx::PgConnection, project: Option<&str>, owner_view: bool, state: &ReadState<'_>) -> Result<Vec<String>, ReadError> {
    if let Some(p) = project { return Ok(vec![p.to_owned()]); }
    if !owner_view {
        let [(bound, _)] = state.grants else { return Err(Error::Unauthorized.into()); };
        return Ok(vec![bound.clone()]);
    }
    let granted: Vec<&str> = state.grants.iter().map(|(id, _)| id.as_str()).collect();
    if granted.is_empty() { return Ok(Vec::new()); }
    Ok(sqlx::query_scalar("SELECT id::text FROM checklist.projects WHERE id = ANY($1::text[]) AND NOT archived ORDER BY id")
        .bind(&granted).fetch_all(db).await?)
}

async fn build_filtered_query(db: &mut sqlx::PgConnection, scope_refs: &[&str], prep: &PreparedTicketArgs) -> Result<Value, ReadError> {
    let epic = match prep.forwarded["epic_id"].as_str() {
        Some(v) => Some(resolve_in_projects(db, scope_refs, KeyKind::Epic, "epic_id", v).await?),
        None => None,
    };
    let triage = match prep.forwarded["triage_id"].as_str() {
        Some(v) => Some(resolve_in_projects(db, scope_refs, KeyKind::Triage, "triage_id", v).await?),
        None => None,
    };
    let keys: Option<Vec<String>> = match prep.forwarded.get("keys").and_then(Value::as_array) {
        Some(arr) => {
            let raw: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            Some(sqlx::query_scalar("SELECT DISTINCT casefold(k COLLATE \"pg_unicode_fast\") FROM unnest($1::text[]) k ORDER BY 1")
                .bind(&raw).fetch_all(&mut *db).await?)
        }
        None => None,
    };
    Ok(prep.source_window_query(epic.as_deref(), triage.as_deref(), keys.as_deref()))
}

fn parse_window_rows(window: &Value) -> Result<Vec<WindowRow>, Error> {
    let arr = window.as_array().ok_or(Error::Conflict)?;
    arr.iter().map(|entry| {
        let raw_key = entry["raw_key"].as_str().map(str::to_owned);
        let unit: KeyedUnit = serde_json::from_value(entry.clone()).map_err(|_| Error::Conflict)?;
        Ok((unit, raw_key))
    }).collect()
}

fn seal_edges(rows: &[WindowRow], binding: &str, (now, has_cursor): (i64, bool), (has_extra, backward): (bool, bool), key: &[u8]) -> Result<(bool, Option<String>, Option<String>), Error> {
    let has_prev = if backward { has_extra } else { has_cursor && !rows.is_empty() };
    let more = if backward { !rows.is_empty() } else { has_extra };
    let next = if more { rows.last().map(|(u, _)| u.cursor.with_backward(false).seal(binding, now, key)).transpose()? } else { None };
    let prev = if has_prev { rows.first().map(|(u, _)| u.cursor.with_backward(true).seal(binding, now, key)).transpose()? } else { None };
    Ok((more, next, prev))
}

async fn hydrate_filtered_tasks(db: &mut sqlx::PgConnection, rows: &[WindowRow], prep: &PreparedTicketArgs, state: &ReadState<'_>) -> Result<(Vec<Value>, bool), ReadError> {
    let mut by_project: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (unit, raw_key) in rows {
        if let (Some(_), Some(key)) = (&unit.id, raw_key.as_ref()) {
            by_project.entry(unit.project_id.as_str()).or_default().push(key.clone());
        }
    }
    let mut hydrated = HashMap::new();
    let mut compact = false;
    for (pid, keys) in by_project {
        compact |= hydrate_project_keys(db, pid, keys, prep, state, &mut hydrated).await?;
    }
    let ordered = rows.iter().filter_map(|(u, _)| u.id.as_deref().and_then(|id| hydrated.remove(&(u.project_id.clone(), id.to_owned())))).collect();
    Ok((ordered, compact))
}

async fn hydrate_project_keys(
    db: &mut sqlx::PgConnection, pid: &str, keys: Vec<String>,
    prep: &PreparedTicketArgs, state: &ReadState<'_>, out: &mut HashMap<(String, String), Value>,
) -> Result<bool, ReadError> {
    let mut sub = json!({"keys": keys, "limit": 200, "facets": "none", "archived": prep.forwarded["archived"].as_bool().unwrap_or(false)});
    for k in ["detail_level", "fields", "http_summary"] {
        if let Some(v) = prep.forwarded.get(k) { sub[k] = v.clone(); }
    }
    let (mut res, _) = projects::ticket_page::page(db, Some(pid), &sub, state).await?;
    let compact = res["detail_level"] == "compact";
    if prep.want_source { hydrate_page_sources(db, Some(pid), &mut res).await?; }
    let Some(tasks) = res["tasks"].as_array_mut() else {
        return Ok(compact);
    };
    for row in tasks.drain(..) {
        if let Some(id) = row["id"].as_str() {
            out.insert((pid.to_owned(), id.to_owned()), row);
        }
    }
    Ok(compact)
}

async fn build_filtered_reply(db: &mut sqlx::PgConnection, project: Option<&str>, prep: &PreparedTicketArgs, state: &ReadState<'_>, (out, rows, tasks, compact, more, next, prev): ReplySpec<'_>) -> Result<Value, ReadError> {
    if !prep.owner_view {
        let mut body = json!({"tasks": tasks, "total": out.matched, "has_more": more, "next_cursor": next, "previous_cursor": prev});
        if compact { body["detail_level"] = json!("compact"); }
        return Ok(body);
    }
    let mut shell_args = prep.forwarded.clone();
    shell_args["keys"] = json!(["__source_filter_shell__"]);
    shell_args["cursor"] = Value::Null;
    let (mut page, _) = projects::ticket_page::page(db, project, &shell_args, state).await?;
    let ordinary: Vec<&str> = rows.iter().filter(|(u, _)| u.group_id.is_none()).filter_map(|(u, _)| u.id.as_deref()).collect();
    if let Some(tp) = page["tickets_page"].as_object_mut() {
        for (k, v) in [("tasks", json!(tasks)), ("scoped_count", json!(out.scoped)), ("matched_count", json!(out.matched)),
            ("has_more", json!(more)), ("next_cursor", json!(next)), ("previous_cursor", json!(prev)), ("ordinary_ids", json!(ordinary))] {
            tp.insert(k.into(), v);
        }
    }
    Ok(page)
}

async fn hydrate_page_sources(db: &mut sqlx::PgConnection, project: Option<&str>, page: &mut Value) -> Result<(), Error> {
    let compact = page["detail_level"] == "compact";
    let tasks = if page.get("tickets_page").is_some() { page["tickets_page"]["tasks"].as_array_mut() } else { page["tasks"].as_array_mut() };
    let Some(tasks) = tasks else { return Ok(()); };
    let keys: Vec<(String, String)> = tasks.iter().filter_map(|r| Some((r["project_id"].as_str().or(project)?.to_owned(), r["id"].as_str()?.to_owned()))).collect();
    let key_refs: Vec<(&str, &str)> = keys.iter().map(|(p, i)| (p.as_str(), i.as_str())).collect();
    let mut sources = load_sources_many(db, &key_refs).await?;
    for row in tasks {
        if let (Some(pid), Some(id)) = (row["project_id"].as_str().or(project).map(str::to_owned), row["id"].as_str().map(str::to_owned))
            && let Some(src) = sources.remove(&(pid, id))
        {
            row["source"] = project_source(src, compact)?;
        }
    }
    Ok(())
}

fn project_source(mut source: Value, compact: bool) -> Result<Value, Error> {
    if compact {
        let fields = source.as_object_mut().ok_or(Error::Conflict)?;
        fields.retain(|key, _| {
            matches!(
                key.as_str(),
                "provider_name"
                    | "category"
                    | "short_ref"
                    | "external_key"
                    | "state_label"
                    | "more_count"
                    | "update_failed"
            )
        });
    }
    Ok(source)
}

async fn attach_sources_facet(db: &mut sqlx::PgConnection, scope_refs: &[&str], owner_view: bool, page: &mut Value) -> Result<(), Error> {
    let sources = load_sources_facet(db, scope_refs).await?;
    if owner_view { page["tickets_page"]["sources"] = json!(sources); } else { page["sources"] = json!(sources); }
    Ok(())
}
