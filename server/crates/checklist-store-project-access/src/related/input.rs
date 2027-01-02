//! Request parsing, query validation, and cursor scope binding for `task_find_related`.

use super::RelatedCaller;
use super::db::SeedTaskRow;
use checklist_domain::identity::{Digest, identifier_valid};
use checklist_store_workspace_queries::related_text::{
    QueryTokens, acceptance_texts, build_fts_or, extract_keys_from, normalize_title,
    tokenize_paths, tokenize_text,
};
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) const DEFAULT_LIMIT: usize = 10;
pub(super) const MAX_LIMIT: usize = 50;

pub(super) struct RelatedQuery {
    title: String,
    body: String,
    acceptance: Vec<String>,
    keywords: Vec<String>,
    pub paths: Vec<String>,
    keys: Vec<String>,
    pub task_id: Option<String>,
    pub epic_id: Option<String>,
    pub include_archived: bool,
    pub limit: usize,
    pub summary: bool,
    pub cursor: Option<String>,
}

pub(super) fn parse_query(args: &Value) -> Result<RelatedQuery, ReadError> {
    let (title, body, acceptance, keywords, paths, keys) = parse_text_fields(args)?;
    let (task_id, epic_id, include_archived, limit, cursor) = parse_option_fields(args)?;
    if args.get("projection").is_some_and(|v| v != "summary_v1") {
        return Err(invalid("projection", "summary_v1"));
    }
    let query = RelatedQuery {
        summary: args["projection"] == "summary_v1",
        title, body, acceptance, keywords, paths, keys,
        task_id, epic_id, include_archived, limit, cursor,
    };
    let empty = query.title.is_empty() && query.body.is_empty() && query.acceptance.is_empty()
        && query.keywords.is_empty() && query.paths.is_empty() && query.keys.is_empty()
        && query.task_id.is_none();
    if empty {
        return Err(invalid("title", "at least one of title, body, acceptance, keywords, paths, keys, or task_id"));
    }
    Ok(query)
}

type TextFields = (String, String, Vec<String>, Vec<String>, Vec<String>, Vec<String>);
type OptFields = (Option<String>, Option<String>, bool, usize, Option<String>);

fn parse_text_fields(args: &Value) -> Result<TextFields, ReadError> {
    Ok((
        opt_text(args.get("title"), "title", 4000)?,
        opt_text(args.get("body"), "body", 16000)?,
        opt_list(args.get("acceptance"), "acceptance", 50, 2000)?,
        opt_list(args.get("keywords"), "keywords", 30, 200)?,
        opt_list(args.get("paths"), "paths", 50, 512)?,
        opt_list(args.get("keys"), "keys", 30, 200)?,
    ))
}

fn parse_option_fields(args: &Value) -> Result<OptFields, ReadError> {
    Ok((
        opt_ident(args.get("task_id"), "task_id")?,
        opt_ident(args.get("epic_id"), "epic_id")?,
        parse_bool(args.get("include_archived"), "include_archived")?,
        parse_limit(args.get("limit"))?,
        opt_cursor(args.get("cursor"))?,
    ))
}

pub(super) fn cursor_scope(caller: RelatedCaller<'_>, project: &str, q: &RelatedQuery) -> Value {
    let fp = json!({
        "title": q.title, "body": q.body, "acceptance": q.acceptance, "keywords": q.keywords,
        "paths": q.paths, "keys": q.keys, "task_id": q.task_id, "epic_id": q.epic_id,
        "include_archived": q.include_archived, "limit": q.limit,
    });
    let qhash = Digest::canonical(&fp).map(|d| d.to_string()).unwrap_or_default();
    json!({
        "kind": "task_find_related_page", "server_id": caller.server_id,
        "incarnation": caller.incarnation, "authority_epoch": caller.authority_epoch,
        "project_id": project, "grant_generation": caller.grant_generation,
        "session_id": caller.session_id, "generation": caller.generation,
        "owner": caller.owner, "query_hash": qhash,
    })
}

pub(super) fn build_signals(q: &RelatedQuery, seed: Option<&SeedTaskRow>, prefix: &str) -> QueryTokens {
    let eff_title = if q.title.is_empty() { seed.map_or("", |s| s.title.as_str()) } else { q.title.as_str() };
    let title_tokens = tokenize_text(eff_title);
    let mut body_tokens = tokenize_text(&q.body);
    for text in q.acceptance.iter().chain(q.keywords.iter()) {
        body_tokens.extend(tokenize_text(text));
    }
    if let Some(s) = seed {
        body_tokens.extend(tokenize_text(&s.brief));
        for text in acceptance_texts(&s.acceptance) { body_tokens.extend(tokenize_text(&text)); }
    }
    let path_tokens = tokenize_paths(&q.paths);
    let mut all_tokens = title_tokens.clone();
    all_tokens.extend(body_tokens.iter().cloned());
    all_tokens.extend(path_tokens.iter().cloned());
    QueryTokens {
        title_norm: normalize_title(eff_title),
        explicit_keys: collect_keys(q, seed, prefix),
        fts_english: build_fts_or(&title_tokens, &body_tokens, &path_tokens, false),
        fts_simple: build_fts_or(&title_tokens, &body_tokens, &path_tokens, true),
        title_tokens, path_tokens, all_tokens,
    }
}

fn collect_keys(q: &RelatedQuery, seed: Option<&SeedTaskRow>, prefix: &str) -> Vec<String> {
    let mut keys = BTreeSet::new();
    let tag = format!("{}-", prefix.to_ascii_uppercase());
    for k in q.keys.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let up = k.to_ascii_uppercase();
        keys.insert(if up.starts_with(&tag) { up } else { k.to_owned() });
    }
    extract_keys_from(&q.title, &tag, &mut keys);
    extract_keys_from(&q.body, &tag, &mut keys);
    for a in &q.acceptance { extract_keys_from(a, &tag, &mut keys); }
    if let Some(s) = seed {
        keys.remove(&s.key.to_ascii_uppercase());
        keys.remove(&s.id);
    }
    keys.into_iter().take(40).collect()
}

fn invalid(field: &str, expected: &str) -> ReadError {
    ReadError::Rule("INVALID_INPUT", json!({"field": field, "expected": expected}))
}

fn opt_text(val: Option<&Value>, field: &str, max: usize) -> Result<String, ReadError> {
    let Some(v) = val.filter(|v| !v.is_null()) else { return Ok(String::new()); };
    let s = v.as_str().ok_or_else(|| invalid(field, "string"))?;
    if s.len() > max || s.contains('\0') { return Err(invalid(field, &format!("UTF-8 string up to {max} bytes"))); }
    Ok(s.trim().to_owned())
}

fn opt_list(val: Option<&Value>, field: &str, max_items: usize, max_len: usize) -> Result<Vec<String>, ReadError> {
    let Some(v) = val.filter(|v| !v.is_null()) else { return Ok(Vec::new()); };
    let arr = v.as_array().ok_or_else(|| invalid(field, "array of strings"))?;
    if arr.len() > max_items { return Err(invalid(field, &format!("at most {max_items} items"))); }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| invalid(field, "array of strings"))?;
        if s.len() > max_len || s.contains('\0') { return Err(invalid(field, &format!("strings up to {max_len} bytes"))); }
        if !s.trim().is_empty() { out.push(s.trim().to_owned()); }
    }
    Ok(out)
}

fn opt_ident(val: Option<&Value>, field: &str) -> Result<Option<String>, ReadError> {
    let Some(v) = val.filter(|v| !v.is_null()) else { return Ok(None); };
    Ok(Some(v.as_str().filter(|s| identifier_valid(s)).ok_or_else(|| invalid(field, "valid identifier"))?.to_owned()))
}

fn parse_bool(val: Option<&Value>, field: &str) -> Result<bool, ReadError> {
    match val {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v.as_bool().ok_or_else(|| invalid(field, "boolean")),
    }
}

fn parse_limit(val: Option<&Value>) -> Result<usize, ReadError> {
    match val {
        None | Some(Value::Null) => Ok(DEFAULT_LIMIT),
        Some(v) => match v.as_i64() {
            Some(n) if (1..=MAX_LIMIT as i64).contains(&n) => Ok(n as usize),
            _ => Err(invalid("limit", "integer between 1 and 50")),
        },
    }
}

fn opt_cursor(val: Option<&Value>) -> Result<Option<String>, ReadError> {
    let Some(v) = val.filter(|v| !v.is_null()) else { return Ok(None); };
    Ok(Some(v.as_str().filter(|s| !s.is_empty() && s.len() <= 4000).ok_or_else(|| invalid("cursor", "non-empty cursor string"))?.to_owned()))
}
