//! Multi-ticket, indexed, resumable receipt scanner for closed-ticket purges (CL-888).
//!
//! Walks `checklist.commands` once in primary-key order using bounded pages (`LIMIT $5`)
//! and bounded payload batches (`4 MiB`), tracking per-ticket key matches plus project-scoped
//! Clause-A / corrupt-payload matches. Finished scans catch up incrementally via
//! `commands_write_xid_idx` and `operations_write_xid_idx`.

mod sql;
mod state;
#[cfg(test)]
mod tests;

use checklist_store_core::Error;
use sql::{
    Body, ReceiptKey, batch_count, drain_body_batches, query_body_batch, query_changed, query_page,
    snapshot_state,
};
use sqlx::PgConnection;
use state::TicketMatches;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

const DEFAULT_PAGE_LIMIT: i64 = 1_000;
const MIN_PAGE_LIMIT: i64 = 10;
const DEFAULT_BODY_BYTES: i64 = 4 * 1024 * 1024;
const MIN_BODY_BYTES: i64 = 1;
const MAX_CATCHUP_ROWS: usize = 10_000;
const MAX_MIN_UNIT_FAILURES: u8 = 2;

pub struct TicketTarget {
    pub task_id: String,
    pub keys: Vec<String>,
}

pub struct TicketReceiptScan {
    pub horizon: String,
    pub snapshot: String,
    pub keys: HashSet<String>,
    pub matched: Vec<(String, String, bool)>,
    pub overflowed: bool,
}

#[derive(Clone, Debug)]
pub struct PurgeReceiptScan {
    project: String,
    limit: i64,
    key_owners: HashMap<String, Vec<usize>>,
    tickets: Vec<TicketMatches>,
    all_keys: Vec<String>,
    initial_horizon: Option<String>,
    initial_snapshot: Option<String>,
    horizon: Option<String>,
    started_at: Instant,
    read_at: Instant,
    after: ReceiptKey,
    page_limit: i64,
    body_bytes: i64,
    walked: bool,
    bodies: VecDeque<Body>,
    shared_matches: BTreeMap<ReceiptKey, bool>,
    shared_overflowed: bool,
    consecutive_min_failures: u8,
}

impl PurgeReceiptScan {
    pub fn new(project: String, targets: Vec<TicketTarget>, limit: i64) -> Self {
        let mut tickets = Vec::with_capacity(targets.len());
        let mut key_owners: HashMap<String, Vec<usize>> = HashMap::new();
        let mut unique = BTreeSet::new();
        for (idx, target) in targets.into_iter().enumerate() {
            let key_set = register_target_keys(idx, target.keys, &mut key_owners, &mut unique);
            tickets.push(TicketMatches {
                task_id: target.task_id,
                keys: key_set,
                matched: BTreeMap::new(),
                overflowed: false,
            });
        }
        let walked = tickets.is_empty();
        let now = Instant::now();
        Self {
            project,
            limit,
            key_owners,
            tickets,
            all_keys: unique.into_iter().collect(),
            initial_horizon: None,
            initial_snapshot: None,
            horizon: None,
            started_at: now,
            read_at: now,
            after: (String::new(), String::new()),
            page_limit: DEFAULT_PAGE_LIMIT,
            body_bytes: DEFAULT_BODY_BYTES,
            walked,
            bodies: VecDeque::new(),
            shared_matches: BTreeMap::new(),
            shared_overflowed: false,
            consecutive_min_failures: 0,
        }
    }

    pub async fn scan_single(
        db: &mut PgConnection,
        project: &str,
        keys: &[String],
        limit: i64,
    ) -> Result<TicketReceiptScan, Error> {
        let target = TicketTarget {
            task_id: String::new(),
            keys: keys.to_vec(),
        };
        let mut scan = Self::new(project.to_owned(), vec![target], limit);
        while !scan.finished() {
            scan.step_unit(db).await?;
        }
        scan.project_ticket("").ok_or(Error::Conflict)
    }

    pub fn finished(&self) -> bool {
        (self.walked && self.bodies.is_empty()) || self.all_overflowed()
    }

    pub fn is_stale(&self, max_idle: Duration, max_age: Duration) -> bool {
        self.read_at.elapsed() > max_idle || self.started_at.elapsed() > max_age
    }

    pub fn last_read_at(&self) -> Instant {
        self.read_at
    }

    pub fn covers_ticket(&self, project: &str, task_id: &str, keys: &[String]) -> bool {
        if self.project != project {
            return false;
        }
        self.tickets
            .iter()
            .find(|entry| entry.task_id == task_id)
            .is_some_and(|entry| keys.iter().all(|key| entry.keys.contains(key)))
    }

    pub async fn step_unit(&mut self, db: &mut PgConnection) -> Result<bool, Error> {
        if self.initial_horizon.is_none() {
            let (horizon, snapshot) = snapshot_state(&mut *db).await?;
            self.initial_horizon = Some(horizon.clone());
            self.initial_snapshot = Some(snapshot);
            self.horizon = Some(horizon);
        }
        if self.finished() {
            return Ok(true);
        }
        if self.bodies.is_empty() {
            self.read_page(db).await?;
        } else {
            self.read_bodies(db).await?;
        }
        self.read_at = Instant::now();
        self.consecutive_min_failures = 0;
        Ok(self.finished())
    }

    /// Record a statement timeout (`57014`) on the current unit. Shrinks page or
    /// body batch size so the next turn retries smaller; returns `true` only once
    /// repeated zero-progress failures at the minimum unit size exhaust retries.
    pub fn note_timeout(&mut self, made_progress: bool) -> bool {
        if !self.bodies.is_empty() && self.body_bytes > MIN_BODY_BYTES {
            self.body_bytes = next_body_bytes(&self.bodies, self.body_bytes);
            self.consecutive_min_failures = 0;
            return false;
        }
        if self.bodies.is_empty() && self.page_limit > MIN_PAGE_LIMIT {
            self.page_limit = (self.page_limit / 4).max(MIN_PAGE_LIMIT);
            self.consecutive_min_failures = 0;
            return false;
        }
        if made_progress {
            self.consecutive_min_failures = 0;
            return false;
        }
        self.consecutive_min_failures = self.consecutive_min_failures.saturating_add(1);
        self.consecutive_min_failures >= MAX_MIN_UNIT_FAILURES
    }

    /// Incrementally refresh a finished scan using `write_xid >= horizon`.
    /// Returns `Ok(false)` when too many rows changed and a fresh scan is cheaper.
    pub async fn catch_up(&mut self, db: &mut PgConnection) -> Result<bool, Error> {
        let Some(old_horizon) = self.horizon.as_deref().filter(|_| self.finished()) else {
            return Err(Error::Conflict);
        };
        let (next_horizon, _) = snapshot_state(&mut *db).await?;
        let changed = query_changed(&mut *db, &self.project, &self.all_keys, old_horizon).await?;
        if changed.len() > MAX_CATCHUP_ROWS {
            return Ok(false);
        }
        let mut pending: VecDeque<Body> = changed.iter().filter_map(pending_body_for).collect();
        let body_hits =
            drain_body_batches(db, &mut pending, &self.all_keys, self.body_bytes).await?;
        self.apply_catch_up(changed, body_hits);
        self.horizon = Some(next_horizon);
        self.read_at = Instant::now();
        Ok(true)
    }

    pub fn project_ticket(&self, task_id: &str) -> Option<TicketReceiptScan> {
        let entry = self.tickets.iter().find(|item| item.task_id == task_id)?;
        let initial_horizon = self.initial_horizon.as_ref()?;
        let initial_snapshot = self.initial_snapshot.as_ref()?;
        let current_horizon = self.horizon.as_ref()?;
        let cap = (self.limit + 1) as usize;
        let merged = merge_receipt_matches(&self.shared_matches, &entry.matched, cap);
        let overflowed =
            self.shared_overflowed || entry.overflowed || merged.len() as i64 > self.limit;
        let horizon = if overflowed {
            initial_horizon.clone()
        } else {
            current_horizon.clone()
        };
        let matched = merged
            .into_iter()
            .map(|((p, c), protected)| (p.clone(), c.clone(), protected))
            .collect();
        Some(TicketReceiptScan {
            horizon,
            snapshot: initial_snapshot.clone(),
            keys: entry.keys.clone(),
            matched,
            overflowed,
        })
    }

    fn all_overflowed(&self) -> bool {
        self.shared_overflowed
            || (!self.tickets.is_empty() && self.tickets.iter().all(|t| t.overflowed))
    }

    async fn read_page(&mut self, db: &mut PgConnection) -> Result<(), Error> {
        let rows = query_page(
            db,
            &self.project,
            &self.all_keys,
            &self.after,
            self.page_limit,
        )
        .await?;
        let walked = rows.last().is_none_or(|last| !last.more);
        if let Some(last) = rows.last() {
            self.after = (last.principal.clone(), last.command_id.clone());
        }
        self.walked = walked;
        for row in rows {
            self.record_page_row(row);
        }
        Ok(())
    }

    async fn read_bodies(&mut self, db: &mut PgConnection) -> Result<(), Error> {
        let count = batch_count(&self.bodies, self.body_bytes);
        let hits = query_body_batch(db, &self.bodies, count, &self.all_keys).await?;
        let drained: HashMap<ReceiptKey, bool> = self
            .bodies
            .drain(..count)
            .map(|body| ((body.principal, body.command), body.protected))
            .collect();
        for hit in hits {
            self.record_body_hit(hit, &drained);
        }
        Ok(())
    }

    fn record_body_hit(&mut self, hit: sql::BodyRow, drained: &HashMap<ReceiptKey, bool>) {
        let key = (hit.principal, hit.command_id);
        let protected = drained.get(&key).copied().unwrap_or(false);
        if hit.corrupt {
            self.insert_shared(key, protected);
        } else {
            self.insert_key_matches(&key, protected, &hit.matched_keys);
        }
    }
}

fn next_body_bytes(bodies: &VecDeque<Body>, current: i64) -> i64 {
    if batch_count(bodies, current) <= 1 {
        MIN_BODY_BYTES
    } else {
        (current / 4).max(MIN_BODY_BYTES)
    }
}

fn register_target_keys(
    idx: usize,
    keys: Vec<String>,
    key_owners: &mut HashMap<String, Vec<usize>>,
    unique: &mut BTreeSet<String>,
) -> HashSet<String> {
    let mut key_set = HashSet::with_capacity(keys.len());
    for key in keys {
        if key_set.insert(key.clone()) {
            key_owners.entry(key.clone()).or_default().push(idx);
            unique.insert(key);
        }
    }
    key_set
}

fn pending_body_for(row: &sql::ChangedRow) -> Option<Body> {
    if !row.terminal || row.scope_match {
        return None;
    }
    Some(Body {
        principal: row.principal.clone(),
        command: row.command_id.clone(),
        payload: row.payload_id?,
        bytes: row.bytes.unwrap_or_default(),
        protected: row.protected,
    })
}

fn merge_receipt_matches<'a>(
    shared: &'a BTreeMap<ReceiptKey, bool>,
    ticket: &'a BTreeMap<ReceiptKey, bool>,
    cap: usize,
) -> BTreeMap<&'a ReceiptKey, bool> {
    let mut merged: BTreeMap<&'a ReceiptKey, bool> = shared
        .iter()
        .take(cap)
        .map(|(key, &protected)| (key, protected))
        .collect();
    for (key, &protected) in ticket {
        if merged.len() >= cap {
            break;
        }
        merged.entry(key).or_insert(protected);
    }
    merged
}
