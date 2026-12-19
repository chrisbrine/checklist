//! Seq-banded, globally budgeted K-way merge of lightweight event keys (CL-716).

#[cfg(test)]
mod tests;

use checklist_store_projects::ReadError;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::future::Future;
use time::OffsetDateTime;

const INITIAL_MIN_CHUNK: i64 = 8;
const MIN_BAND_SPAN: i64 = 512;

pub(super) type CandidateKey = (i64, OffsetDateTime);
pub(super) type ProbeReq = (usize, i64, i64);

pub(super) trait CandidateSource {
    fn fetch(
        &mut self,
        reqs: &[ProbeReq],
        upper_seq: i64,
    ) -> impl Future<Output = Result<Vec<(usize, CandidateKey)>, ReadError>> + Send;
}

struct ProjectCursor {
    fetched_up_to: i64,
    next_chunk: i64,
    exhausted: bool,
    buf: VecDeque<CandidateKey>,
}

type HeapEntry = (i64, bool, usize);

struct BandMerge {
    cursors: Vec<ProjectCursor>,
    heap: BinaryHeap<Reverse<HeapEntry>>,
    top_seqs: BinaryHeap<i64>,
    head_seq: i64,
    budget: usize,
}

/// Merge up to `budget` earliest candidate event keys across `project_count` projects.
/// Expanding `seq` bands avoid scanning deep per-project history when early events fill `budget`.
pub(super) async fn merge_project_keys<S: CandidateSource>(
    project_count: usize,
    after_seq: i64,
    head_seq: i64,
    budget: usize,
    source: &mut S,
) -> Result<Vec<CandidateKey>, ReadError> {
    if project_count == 0 || budget == 0 || after_seq >= head_seq {
        return Ok(Vec::new());
    }
    let mut band_after = after_seq;
    let mut band_span = (budget as i64).saturating_mul(2).max(MIN_BAND_SPAN);
    let mut retained = Vec::with_capacity(budget);
    while retained.len() < budget && band_after < head_seq {
        let band_upper = head_seq.min(band_after.saturating_add(band_span));
        let need = budget - retained.len();
        merge_band(
            project_count,
            band_after,
            band_upper,
            need,
            source,
            &mut retained,
        )
        .await?;
        band_after = band_upper;
        band_span = band_span.saturating_mul(8);
    }
    Ok(retained)
}

async fn merge_band<S: CandidateSource>(
    project_count: usize,
    after_seq: i64,
    head_seq: i64,
    budget: usize,
    source: &mut S,
    out: &mut Vec<CandidateKey>,
) -> Result<(), ReadError> {
    let mut state = BandMerge::new(project_count, after_seq, head_seq, budget);
    let init_reqs: Vec<ProbeReq> = state
        .cursors
        .iter()
        .enumerate()
        .map(|(i, c)| (i, c.fetched_up_to, c.next_chunk))
        .collect();
    let init_rows = source.fetch(&init_reqs, head_seq).await?;
    state.ingest(&init_reqs, head_seq, init_rows);

    let target_len = out.len() + budget;
    while out.len() < target_len {
        let Some(Reverse((_, is_lazy, idx))) = state.heap.pop() else {
            break;
        };
        if !is_lazy {
            out.extend(state.cursors[idx].buf.pop_front());
            state.push_project(idx);
            continue;
        }
        let reqs = state.collect_refill_reqs(idx, target_len - out.len());
        if reqs.is_empty() {
            continue;
        }
        let upper = state.effective_upper();
        let rows = source.fetch(&reqs, upper).await?;
        state.ingest(&reqs, upper, rows);
    }
    Ok(())
}

impl BandMerge {
    fn new(project_count: usize, after_seq: i64, head_seq: i64, budget: usize) -> Self {
        let (b, n) = (budget as i64, project_count as i64);
        let chunk = ((b + n - 1) / n).clamp(INITIAL_MIN_CHUNK.min(b), b);
        let mk = |_| ProjectCursor {
            fetched_up_to: after_seq,
            next_chunk: chunk,
            exhausted: false,
            buf: VecDeque::new(),
        };
        Self {
            cursors: (0..project_count).map(mk).collect(),
            heap: BinaryHeap::with_capacity(project_count),
            top_seqs: BinaryHeap::with_capacity(budget),
            head_seq,
            budget,
        }
    }

    fn effective_upper(&self) -> i64 {
        if self.top_seqs.len() == self.budget {
            let cap = self.top_seqs.peek().copied().unwrap_or(self.head_seq);
            self.head_seq.min(cap.saturating_sub(1))
        } else {
            self.head_seq
        }
    }

    fn ingest(&mut self, reqs: &[ProbeReq], upper: i64, rows: Vec<(usize, CandidateKey)>) {
        let mut counts = vec![0i64; self.cursors.len()];
        for (idx, key) in rows {
            self.cursors[idx].buf.push_back(key);
            counts[idx] += 1;
            self.record_seq(key.0);
        }
        for &(idx, after, limit) in reqs {
            self.finish_cursor(idx, after, limit, counts[idx], upper);
        }
    }

    fn record_seq(&mut self, seq: i64) {
        if self.top_seqs.len() < self.budget {
            self.top_seqs.push(seq);
        } else if self.top_seqs.peek().is_some_and(|&top| seq < top) {
            self.top_seqs.pop();
            self.top_seqs.push(seq);
        }
    }

    fn finish_cursor(&mut self, idx: usize, after: i64, limit: i64, got: i64, upper: i64) {
        let c = &mut self.cursors[idx];
        if got < limit {
            c.fetched_up_to = upper;
            c.exhausted = true;
        } else {
            let last = c.buf.back().map_or(after, |k| k.0);
            c.fetched_up_to = last;
            c.exhausted = last >= upper;
            c.next_chunk = limit.saturating_mul(4).min(self.budget as i64);
        }
        self.push_project(idx);
    }

    fn push_project(&mut self, idx: usize) {
        let c = &self.cursors[idx];
        if let Some(front) = c.buf.front() {
            self.heap.push(Reverse((front.0, false, idx)));
        } else if !c.exhausted {
            self.heap
                .push(Reverse((c.fetched_up_to.saturating_add(1), true, idx)));
        }
    }

    fn collect_refill_reqs(&mut self, first_idx: usize, remaining: usize) -> Vec<ProbeReq> {
        let mut indices = vec![first_idx];
        while let Some(Reverse((_, true, idx))) = self.heap.peek().copied() {
            self.heap.pop();
            indices.push(idx);
        }
        let (upper, rem) = (self.effective_upper(), remaining as i64);
        let solo = self.heap.is_empty() && indices.len() == 1;
        indices
            .into_iter()
            .filter_map(|idx| self.next_req(idx, upper, rem, solo))
            .collect()
    }

    fn next_req(&mut self, idx: usize, upper: i64, rem: i64, solo: bool) -> Option<ProbeReq> {
        let c = &mut self.cursors[idx];
        if c.fetched_up_to >= upper {
            c.exhausted = true;
            return None;
        }
        let limit = if solo { rem } else { c.next_chunk.min(rem) };
        Some((idx, c.fetched_up_to, limit))
    }
}
