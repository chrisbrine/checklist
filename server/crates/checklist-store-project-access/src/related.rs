//! Read-only related and likely-duplicate ticket discovery (`task_find_related`, CL-725).

mod db;
mod format;
mod input;

use checklist_store_workspace_queries::related_text::{CandidateInput, RankedDecision, SeedRel, rank_candidates, rank_decisions};
use checklist_store_projects::{
    ReadError,
    cursor_token::{open_offset, seal_offset},
    triage_deltas::TriageReadCaller,
};
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::BTreeSet;

/// Caller identity and scope binding for `task_find_related`.
pub type RelatedCaller<'a> = TriageReadCaller<'a>;

/// Compare a proposed change against existing and completed work in one authorized project.
pub async fn find_related(
    db: &mut PgConnection,
    caller: RelatedCaller<'_>,
    project: &str,
    args: &Value,
    cursor_key: &[u8; 32],
) -> Result<Value, ReadError> {
    let query = input::parse_query(args)?;
    let scope = input::cursor_scope(caller, project, &query);
    let offset = query.cursor.as_deref()
        .map(|tok| open_offset(cursor_key, &scope, tok))
        .transpose()?.unwrap_or(0) as usize;
    let header = db::load_project_header(db, project).await?;
    let seed = match query.task_id.as_deref() {
        Some(tid) => Some(db::load_seed_task(db, project, tid).await?),
        None => None,
    };
    let signals = input::build_signals(&query, seed.as_ref(), &header.key_prefix);
    let loaded = db::load_candidates(db, project, &query, &signals).await?;
    finish_page(db, (caller, project, cursor_key, &scope, offset), (&header, &query, seed.as_ref(), &signals, &loaded)).await
}

async fn finish_page(
    db: &mut PgConnection,
    (caller, project, cursor_key, scope, offset): (RelatedCaller<'_>, &str, &[u8; 32], &Value, usize),
    (header, query, seed, signals, loaded): (&db::ProjectHeader, &input::RelatedQuery, Option<&db::SeedTaskRow>, &checklist_store_workspace_queries::related_text::QueryTokens, &db::LoadedCandidates),
) -> Result<Value, ReadError> {
    let eff_epic = query.epic_id.as_deref().or_else(|| seed.and_then(|s| s.epic_id.as_deref()));
    let inputs: Vec<CandidateInput<'_>> = loaded.rows.iter().map(db::CandidateRow::as_input).collect();
    let rels: Vec<SeedRel<'_>> = loaded.seed_relations.iter().map(db::SeedRelationRow::as_rel).collect();
    let ranked = rank_candidates((query.task_id.as_deref(), eff_epic), signals, &inputs, &loaded.exact_key_ids, &rels);
    let decisions = score_pinned(header, signals, &ranked, &loaded.rows, seed);
    let total_matching = ranked.len();
    let page_items: Vec<_> = ranked.iter().skip(offset).take(query.limit).collect();
    let has_more = offset + page_items.len() < total_matching;
    let next_cursor = has_more.then(|| seal_offset(cursor_key, scope, (offset + page_items.len()) as i64)).transpose()?;
    let page_ids: Vec<String> = page_items.iter().map(|m| loaded.rows[m.index].id.clone()).collect();
    let evidence = db::hydrate_evidence(db, project, &page_ids, query.include_archived, (caller.owner, caller.session_id)).await?;
    let ctx = format::ResponseCtx {
        project, header, query, signals, rows: &loaded.rows,
        all_ranked: &ranked, page_items: &page_items, evidence: &evidence, decisions: &decisions,
        page: format::PageMeta { limit: query.limit, offset, total_matching, pool_truncated: loaded.pool_truncated, has_more, next_cursor },
    };
    Ok(format::build_response(&ctx))
}

fn score_pinned(
    header: &db::ProjectHeader,
    signals: &checklist_store_workspace_queries::related_text::QueryTokens,
    ranked: &[checklist_store_workspace_queries::related_text::RankedMatch],
    rows: &[db::CandidateRow],
    seed: Option<&db::SeedTaskRow>,
) -> Vec<RankedDecision> {
    let (mut kinds, mut tags) = (BTreeSet::new(), BTreeSet::new());
    if let Some(s) = seed {
        kinds.insert(s.kind.as_str());
        tags.extend(s.tag_ids.as_array().into_iter().flatten().filter_map(Value::as_str));
    }
    for m in ranked.iter().take(10) {
        let r = &rows[m.index];
        kinds.insert(r.kind.as_str());
        tags.extend(r.tag_ids.as_array().into_iter().flatten().filter_map(Value::as_str));
    }
    rank_decisions(&header.pinned_decisions, signals, &kinds, &tags)
}

#[cfg(test)]
#[path = "related/tests.rs"]
mod tests;
