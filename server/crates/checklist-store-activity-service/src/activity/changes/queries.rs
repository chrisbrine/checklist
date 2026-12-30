//! Indexed, partition-pruned, globally bounded event reads for `changes_list` (CL-642, CL-716).

pub(super) use super::hydrate::{HydratedContext, MessageMeta, RecordKey, Viewer, hydrate_retained};
use super::merge::{CandidateKey, CandidateSource, ProbeReq, merge_project_keys};
use super::scope::{ProjectTargets, ResolvedScope};
use crate::activity::Coverage;
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::BTreeMap;
use time::OffsetDateTime;

#[derive(Clone, Debug)]
pub(super) struct RawEvent {
    pub(super) seq: i64,
    pub(super) id: String,
    pub(super) project_id: String,
    pub(super) entity_id: String,
    pub(super) entity_kind: String,
    pub(super) actor: String,
    pub(super) kind: String,
    pub(super) occurred_at: String,
    pub(super) occurred_epoch: i64,
    pub(super) payload: Value,
}

pub(super) struct EventFetch<'a> {
    pub(super) project: &'a str,
    pub(super) entity_ids: &'a [String],
    pub(super) after_seq: i64,
    pub(super) head_seq: i64,
    pub(super) min_at: &'a str,
    pub(super) max_at: &'a str,
    pub(super) viewer: Viewer<'a>,
    pub(super) limit: i64,
}

type EventRow = (i64, String, String, String, String, String, String, String, i64, Value);

pub(super) async fn fetch_scoped_events(
    db: &mut PgConnection,
    resolved: &ResolvedScope,
    coverage: &Coverage,
    bounds: (i64, i64, &str, &str, i64),
) -> Result<(Vec<RawEvent>, HydratedContext), ReadError> {
    let (after_seq, head_seq, min_at, max_at, raw_limit) = bounds;
    let active: Vec<&ProjectTargets> = resolved
        .per_project
        .iter()
        .filter(|t| !t.entity_ids.is_empty())
        .collect();
    if active.is_empty() || after_seq >= head_seq || raw_limit <= 0 {
        return Ok((Vec::new(), HydratedContext::default()));
    }
    let viewer = Viewer {
        owner: coverage.owner(),
        session: coverage.subject().issuer_id(),
        generation: coverage.subject().generation(),
    };
    let rows = if active.len() == 1 && head_seq.saturating_sub(after_seq) <= raw_limit * 2 {
        let t = active[0];
        let req = EventFetch {
            project: &t.project_id,
            entity_ids: &t.entity_ids,
            after_seq,
            head_seq,
            min_at,
            max_at,
            viewer,
            limit: raw_limit,
        };
        fetch_project_events(db, &req).await?
    } else {
        fetch_merged_targets(db, &active, viewer, bounds).await?
    };
    let hydrated = hydrate_retained(db, &rows, &resolved.subjects, viewer).await?;
    Ok((rows, hydrated))
}

struct PgCandidateSource<'a> {
    db: &'a mut PgConnection,
    active: &'a [&'a ProjectTargets],
    index_by_project: BTreeMap<&'a str, usize>,
    min_at: &'a str,
    max_at: &'a str,
    viewer: Viewer<'a>,
}

impl CandidateSource for PgCandidateSource<'_> {
    async fn fetch(
        &mut self,
        reqs: &[ProbeReq],
        upper_seq: i64,
    ) -> Result<Vec<(usize, CandidateKey)>, ReadError> {
        if let &[(idx, after, limit)] = reqs {
            let t = self.active[idx];
            let rows: Vec<(i64, OffsetDateTime)> = sqlx::query_as(CANDIDATE_KEYS_SINGLE_SQL)
                .bind(&t.project_id).bind(&t.entity_ids).bind(after).bind(upper_seq)
                .bind(self.min_at).bind(self.max_at)
                .bind(self.viewer.owner).bind(self.viewer.session).bind(self.viewer.generation)
                .bind(limit)
                .fetch_all(&mut *self.db).await?;
            return Ok(rows.into_iter().map(|k| (idx, k)).collect());
        }
        let (rp, ra, rl, tp, te) = pack_probe_arrays(self.active, reqs);
        let rows: Vec<(String, i64, OffsetDateTime)> = sqlx::query_as(CANDIDATE_KEYS_BATCH_SQL)
            .bind(&rp).bind(&ra).bind(&rl).bind(&tp).bind(&te).bind(upper_seq)
            .bind(self.min_at).bind(self.max_at)
            .bind(self.viewer.owner).bind(self.viewer.session).bind(self.viewer.generation)
            .fetch_all(&mut *self.db).await?;
        Ok(rows
            .into_iter()
            .filter_map(|(p, seq, at)| Some((*self.index_by_project.get(p.as_str())?, (seq, at))))
            .collect())
    }
}

async fn fetch_merged_targets(
    db: &mut PgConnection,
    active: &[&ProjectTargets],
    viewer: Viewer<'_>,
    (after_seq, head_seq, min_at, max_at, raw_limit): (i64, i64, &str, &str, i64),
) -> Result<Vec<RawEvent>, ReadError> {
    let index_by_project = active.iter().enumerate().map(|(i, t)| (t.project_id.as_str(), i)).collect();
    let mut source = PgCandidateSource { db, active, index_by_project, min_at, max_at, viewer };
    let keys = merge_project_keys(active.len(), after_seq, head_seq, raw_limit as usize, &mut source).await?;
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let (seqs, times): (Vec<i64>, Vec<OffsetDateTime>) = keys.into_iter().unzip();
    let rows: Vec<EventRow> = sqlx::query_as(EVENT_ROWS_BY_KEYS_SQL)
        .bind(&times).bind(&seqs).bind(min_at).bind(max_at)
        .fetch_all(source.db).await?;
    Ok(rows.into_iter().map(row_to_raw_event).collect())
}

type PackedProbe = (Vec<String>, Vec<i64>, Vec<i64>, Vec<String>, Vec<String>);

fn pack_probe_arrays(active: &[&ProjectTargets], reqs: &[ProbeReq]) -> PackedProbe {
    let (mut rp, mut ra, mut rl, mut tp, mut te) =
        (Vec::with_capacity(reqs.len()), Vec::with_capacity(reqs.len()), Vec::with_capacity(reqs.len()), Vec::new(), Vec::new());
    for &(idx, after, limit) in reqs {
        let t = active[idx];
        rp.push(t.project_id.clone());
        ra.push(after);
        rl.push(limit);
        for eid in &t.entity_ids {
            tp.push(t.project_id.clone());
            te.push(eid.clone());
        }
    }
    (rp, ra, rl, tp, te)
}

pub(super) async fn fetch_project_events(
    db: &mut PgConnection,
    req: &EventFetch<'_>,
) -> Result<Vec<RawEvent>, ReadError> {
    if req.entity_ids.is_empty() || req.after_seq >= req.head_seq {
        return Ok(Vec::new());
    }
    let rows: Vec<EventRow> = sqlx::query_as(PROJECT_EVENTS_SQL)
        .bind(req.project).bind(req.entity_ids).bind(req.after_seq).bind(req.head_seq)
        .bind(req.min_at).bind(req.max_at)
        .bind(req.viewer.owner).bind(req.viewer.session).bind(req.viewer.generation)
        .bind(req.limit)
        .fetch_all(db).await?;
    Ok(rows.into_iter().map(row_to_raw_event).collect())
}

fn row_to_raw_event(
    (seq, id, project_id, entity_id, entity_kind, actor, kind, occurred_at, occurred_epoch, payload): EventRow,
) -> RawEvent {
    RawEvent { seq, id, project_id, entity_id, entity_kind, actor, kind, occurred_at, occurred_epoch, payload }
}

const CANDIDATE_KEYS_BATCH_SQL: &str = include_str!("sql/candidate_keys_batch.sql");
const CANDIDATE_KEYS_SINGLE_SQL: &str = include_str!("sql/candidate_keys_single.sql");
const EVENT_ROWS_BY_KEYS_SQL: &str = include_str!("sql/event_rows_by_keys.sql");
const PROJECT_EVENTS_SQL: &str = include_str!("sql/project_events.sql");
