use checklist_store_core::{Error, Lane, Primary};
use checklist_store_operations::maintenance::Sweep;
use checklist_store_records_service::retention_records::{
    PURGE_LIMIT, PurgeReceiptScan, ReadyPurgeTicket, SharedPreviews,
};
use checklist_store_retention::retention_records::DueTicket;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::time::Duration;

pub(super) const MAX_CACHED_PROJECTS: usize = 4;
const SCAN_MAX_IDLE: Duration = Duration::from_secs(2 * 3600);
const SCAN_MAX_AGE: Duration = Duration::from_secs(6 * 3600);
const MAX_LOCK_RETRIES: u8 = 3;

#[derive(Default)]
pub struct RetentionSweep {
    pub(super) state: tokio::sync::Mutex<SweepState>,
}

#[derive(Clone, Default)]
pub(in crate::production) enum IdleCursor {
    #[default]
    Unset,
    FromStart,
    After(String),
}

#[derive(Default)]
pub(super) struct SweepState {
    pub(super) scans: HashMap<String, ActiveProjectScan>,
    lock_streak: Option<(String, String, u8)>,
    persisted_revision: Option<i64>,
    idle_cursor: IdleCursor,
}

pub(super) struct ActiveProjectScan {
    pub(super) project: String,
    pub(super) receipts: PurgeReceiptScan,
    pub(super) previews: Option<SharedPreviews>,
    pub(super) needs_catch_up: bool,
}

pub(super) enum ScanStep {
    Ready,
    Yielded,
    Failed(Error),
}

pub(super) enum TicketChoice<'a> {
    DoneEvidence,
    Blocked,
    Ready(&'a ReadyPurgeTicket),
    Uncovered,
}

impl RetentionSweep {
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) async fn take_matching(
        &self,
        project: &str,
        first: &ReadyPurgeTicket,
    ) -> Option<ActiveProjectScan> {
        let scan = self.state.lock().await.scans.remove(project)?;
        let fresh = !scan.receipts.is_stale(SCAN_MAX_IDLE, SCAN_MAX_AGE);
        (fresh
            && scan
                .receipts
                .covers_ticket(project, &first.task_id, &first.keys))
        .then_some(scan)
    }

    pub(super) async fn store_scan(&self, scan: ActiveProjectScan) {
        self.state.lock().await.insert_scan(scan);
    }

    pub(super) async fn clear_lock_streak(&self) {
        self.state.lock().await.lock_streak = None;
    }

    pub(in crate::production) async fn idle_start(
        &self,
        persisted_revision: Option<i64>,
        persisted_project: Option<&str>,
    ) -> (Option<String>, bool) {
        let mut state = self.state.lock().await;
        if state.persisted_revision != persisted_revision {
            state.persisted_revision = persisted_revision;
            state.idle_cursor = IdleCursor::Unset;
        }
        match &state.idle_cursor {
            IdleCursor::Unset => match persisted_project {
                Some(project) => (Some(project.to_owned()), true),
                None => (None, false),
            },
            IdleCursor::FromStart => (None, false),
            IdleCursor::After(project) => (Some(project.clone()), false),
        }
    }

    pub(in crate::production) async fn set_idle_cursor(
        &self,
        persisted_revision: Option<i64>,
        cursor: IdleCursor,
    ) {
        let mut state = self.state.lock().await;
        state.persisted_revision = persisted_revision;
        state.idle_cursor = cursor;
    }

    pub(super) async fn settle_ticket(
        &self,
        project: &str,
        next: &mut Sweep,
        ticket: String,
        error: Option<Error>,
    ) -> ControlFlow<Error, Option<Error>> {
        self.state
            .lock()
            .await
            .settle_ticket(project, next, ticket, error)
    }
}

impl SweepState {
    pub(super) fn insert_scan(&mut self, scan: ActiveProjectScan) {
        self.scans.insert(scan.project.clone(), scan);
        while self.scans.len() > MAX_CACHED_PROJECTS {
            self.evict_oldest();
        }
    }

    fn evict_oldest(&mut self) {
        let oldest = self
            .scans
            .iter()
            .min_by_key(|(_, entry)| entry.receipts.last_read_at())
            .map(|(key, _)| key.clone());
        if let Some(key) = oldest {
            self.scans.remove(&key);
        }
    }

    pub(super) fn settle_ticket(
        &mut self,
        project: &str,
        next: &mut Sweep,
        ticket: String,
        error: Option<Error>,
    ) -> ControlFlow<Error, Option<Error>> {
        let Some(error) = error else {
            self.lock_streak = None;
            next.ticket = Some(ticket);
            return ControlFlow::Continue(None);
        };
        if error.sqlstate() == Some("55P03")
            && self.bump_lock_streak(project, &ticket) < MAX_LOCK_RETRIES
        {
            next.tickets_complete = false;
            return ControlFlow::Break(error);
        }
        self.lock_streak = None;
        next.ticket = Some(ticket);
        ControlFlow::Continue(Some(error))
    }

    fn bump_lock_streak(&mut self, project: &str, ticket: &str) -> u8 {
        match &mut self.lock_streak {
            Some((p, t, count)) if p == project && t == ticket => {
                *count = count.saturating_add(1);
                *count
            }
            slot => {
                *slot = Some((project.to_owned(), ticket.to_owned(), 1));
                1
            }
        }
    }
}

pub(super) fn take_placeholder(active: &mut ActiveProjectScan) -> ActiveProjectScan {
    std::mem::replace(
        active,
        ActiveProjectScan {
            project: String::new(),
            receipts: PurgeReceiptScan::new(String::new(), Vec::new(), PURGE_LIMIT),
            previews: None,
            needs_catch_up: false,
        },
    )
}

pub(super) async fn catch_up_scan(
    primary: &Primary,
    active: &mut ActiveProjectScan,
) -> Result<bool, Error> {
    let (mut snap, _) = primary.begin(Lane::Snapshot).await?;
    let ok = active.receipts.catch_up(&mut snap).await?;
    snap.commit().await?;
    Ok(ok)
}

pub(super) fn classify_ticket<'a>(
    project: &str,
    ticket: &DueTicket,
    blocked: &HashSet<String>,
    ready_by_id: &HashMap<&str, &'a ReadyPurgeTicket>,
    active: &ActiveProjectScan,
) -> TicketChoice<'a> {
    if ticket.done_evidence {
        return TicketChoice::DoneEvidence;
    }
    if blocked.contains(&ticket.id) {
        return TicketChoice::Blocked;
    }
    match ready_by_id.get(ticket.id.as_str()).copied() {
        Some(ready)
            if active
                .receipts
                .covers_ticket(project, &ready.task_id, &ready.keys) =>
        {
            TicketChoice::Ready(ready)
        }
        _ => TicketChoice::Uncovered,
    }
}
