//! Formula-derived ceiling table for the six representative workflow classes.
//!
//! Every shipped ceiling is derived by one uniform rule (`derive_budget`) from the
//! 5-run combined Pass 38 rework-tree disposable PostgreSQL 19.0 maximum `M`
//! (base `ed433c48` + CL-713 + CL-716 + migration `70240`, corpus
//! `wl_disposable_120t_180m_154j_12o`, per-backend `pg_stat_get_backend_io` buffer I/O):
//! - `max_queries = M + 1` (observed variance: 0 across all 5 runs)
//! - `max_pg_result_bytes = ceil(1.20 * M) + 256` (variance <= 15 B)
//! - `max_app_result_bytes = 0` when `M == 0`, else `ceil(1.20 * M) + 256`
//! - `max_temp_bytes = 0`
//! - `max_buffer_reads = ceil(1.25 * M) + 64` (per-backend variance <= 24 buffers)
//! - `max_buffer_reads_per_result = ceil_1dp(max_buffer_reads / useful_results)`
//! - `max_empty_claims = M` (exact scenario count)
//! - `max_tx_max_ms = 3 * ceil(M_ms) + 200` (debug build + shared host jitter)
//! - `max_lock_wait_ms = 0` when `M == 0`, else `3 * M + 200`
//! - `max_window_peak_alloc_bytes = (ceil(1.50 * M_kib) + 512) * 1024`

use super::budgets::WorkflowBudget;

#[derive(Clone, Copy, Debug)]
pub(crate) struct MeasuredBaseline {
    pub(crate) id: &'static str,
    pub(crate) category: &'static str,
    pub(crate) queries: u64,
    pub(crate) pg_result_bytes: u64,
    pub(crate) app_result_bytes: u64,
    pub(crate) buffer_reads: u64,
    pub(crate) useful_results: u64,
    pub(crate) empty_claims: u64,
    pub(crate) tx_max_ms_ceil: u64,
    pub(crate) lock_wait_ms: u64,
    pub(crate) peak_alloc_kib: u64,
}

const fn derive_budget(m: MeasuredBaseline) -> WorkflowBudget {
    let max_pg_result_bytes = (m.pg_result_bytes * 120).div_ceil(100) + 256;
    let max_app_result_bytes = if m.app_result_bytes == 0 {
        0
    } else {
        (m.app_result_bytes * 120).div_ceil(100) + 256
    };
    let max_buffer_reads = (m.buffer_reads * 125).div_ceil(100) + 64;
    let max_buffer_reads_per_result = if m.useful_results > 0 {
        Some((max_buffer_reads * 10).div_ceil(m.useful_results) as f64 / 10.0)
    } else {
        None
    };
    let max_lock_wait_ms = if m.lock_wait_ms == 0 {
        0
    } else {
        m.lock_wait_ms * 3 + 200
    };
    let max_alloc_kib = (m.peak_alloc_kib * 150).div_ceil(100) + 512;
    WorkflowBudget {
        id: m.id,
        category: m.category,
        max_queries: m.queries + 1,
        max_pg_result_bytes,
        max_app_result_bytes,
        max_temp_bytes: 0,
        max_buffer_reads,
        max_buffer_reads_per_result,
        max_empty_claims: m.empty_claims,
        max_tx_max_ms: (m.tx_max_ms_ceil * 3 + 200) as f64,
        max_lock_wait_ms,
        max_window_peak_alloc_bytes: max_alloc_kib * 1024,
    }
}

pub(crate) const MEASURED_BASELINES: [MeasuredBaseline; 13] = [
    MeasuredBaseline {
        id: "read_ticket_page_compact",
        category: "reads",
        queries: 10,
        pg_result_bytes: 17_453,
        app_result_bytes: 11_458,
        buffer_reads: 129,
        useful_results: 50,
        empty_claims: 0,
        tx_max_ms_ceil: 68,
        lock_wait_ms: 0,
        peak_alloc_kib: 847,
    },
    MeasuredBaseline {
        id: "read_task_context",
        category: "reads",
        queries: 23,
        pg_result_bytes: 5_752,
        app_result_bytes: 4_380,
        buffer_reads: 1_163,
        useful_results: 1,
        empty_claims: 0,
        tx_max_ms_ceil: 112,
        lock_wait_ms: 0,
        peak_alloc_kib: 829,
    },
    MeasuredBaseline {
        id: "read_browser_rich_tickets",
        category: "reads",
        queries: 14,
        pg_result_bytes: 28_231,
        app_result_bytes: 14_601,
        buffer_reads: 223,
        useful_results: 25,
        empty_claims: 0,
        tx_max_ms_ceil: 18,
        lock_wait_ms: 0,
        peak_alloc_kib: 1_122,
    },
    MeasuredBaseline {
        id: "claim_work_productive",
        category: "claims",
        queries: 70,
        pg_result_bytes: 6_578,
        app_result_bytes: 1_965,
        // TEMPORARY, CL-769 dual write (orchestrator decision, 19 Dec 2026): the reference
        // trigger also writes the compact L3 layout, a bounded cost per written source (index
        // probes and inserts, no scans). Measured maximum 4,166 (pre-L3 2,741). Phase C retires
        // epic_incoming_refs and must restore this budget to at most the pre-L3 3,491.
        buffer_reads: 4_166,
        useful_results: 1,
        empty_claims: 0,
        tx_max_ms_ceil: 121,
        lock_wait_ms: 0,
        peak_alloc_kib: 909,
    },
    MeasuredBaseline {
        id: "claim_work_contended",
        category: "claims",
        queries: 49,
        pg_result_bytes: 4_944,
        app_result_bytes: 39,
        buffer_reads: 323,
        useful_results: 0,
        empty_claims: 1,
        tx_max_ms_ceil: 30,
        lock_wait_ms: 0,
        peak_alloc_kib: 904,
    },
    MeasuredBaseline {
        id: "claim_work_lock_wait",
        category: "claims",
        queries: 70,
        pg_result_bytes: 6_578,
        app_result_bytes: 1_965,
        buffer_reads: 1_662,
        useful_results: 1,
        empty_claims: 0,
        tx_max_ms_ceil: 134,
        lock_wait_ms: 58,
        peak_alloc_kib: 913,
    },
    MeasuredBaseline {
        id: "change_feed_initial",
        category: "change_feeds",
        queries: 18,
        pg_result_bytes: 2_932,
        app_result_bytes: 1_882,
        buffer_reads: 442,
        useful_results: 2,
        empty_claims: 0,
        tx_max_ms_ceil: 14,
        lock_wait_ms: 0,
        peak_alloc_kib: 899,
    },
    MeasuredBaseline {
        id: "change_feed_steady_empty",
        category: "change_feeds",
        queries: 15,
        pg_result_bytes: 1_519,
        app_result_bytes: 318,
        buffer_reads: 95,
        useful_results: 0,
        empty_claims: 0,
        tx_max_ms_ceil: 5,
        lock_wait_ms: 0,
        peak_alloc_kib: 894,
    },
    MeasuredBaseline {
        id: "retention_scan_turn",
        category: "retention",
        queries: 17,
        pg_result_bytes: 409,
        app_result_bytes: 0,
        buffer_reads: 1_123,
        useful_results: 1,
        empty_claims: 0,
        tx_max_ms_ceil: 6,
        lock_wait_ms: 0,
        peak_alloc_kib: 906,
    },
    MeasuredBaseline {
        id: "queue_claim_productive",
        category: "background_queues",
        queries: 24,
        pg_result_bytes: 1_040,
        app_result_bytes: 256,
        buffer_reads: 150,
        useful_results: 4,
        empty_claims: 0,
        tx_max_ms_ceil: 3,
        lock_wait_ms: 0,
        peak_alloc_kib: 901,
    },
    MeasuredBaseline {
        id: "queue_claim_empty_poll",
        category: "background_queues",
        queries: 20,
        pg_result_bytes: 460,
        app_result_bytes: 0,
        buffer_reads: 368,
        useful_results: 0,
        empty_claims: 5,
        tx_max_ms_ceil: 4,
        lock_wait_ms: 0,
        peak_alloc_kib: 901,
    },
    MeasuredBaseline {
        id: "backup_preseal_batch",
        category: "backups",
        queries: 24,
        pg_result_bytes: 1_970,
        app_result_bytes: 10_240,
        buffer_reads: 685,
        useful_results: 10,
        empty_claims: 0,
        tx_max_ms_ceil: 4,
        lock_wait_ms: 0,
        peak_alloc_kib: 2_681,
    },
    MeasuredBaseline {
        id: "backup_incremental_capture",
        category: "backups",
        queries: 175,
        pg_result_bytes: 14_617,
        app_result_bytes: 10_240,
        // TEMPORARY, CL-769 dual write (as claim_work_productive above): measured maximum 3,620
        // (pre-L3 2,678). Phase C must restore this budget to at most the pre-L3 3,412.
        buffer_reads: 3_620,
        useful_results: 1,
        empty_claims: 0,
        tx_max_ms_ceil: 30,
        lock_wait_ms: 0,
        peak_alloc_kib: 1_470,
    },
];

pub(crate) const WORKFLOW_BUDGETS: &[WorkflowBudget] = &[
    derive_budget(MEASURED_BASELINES[0]),
    derive_budget(MEASURED_BASELINES[1]),
    derive_budget(MEASURED_BASELINES[2]),
    derive_budget(MEASURED_BASELINES[3]),
    derive_budget(MEASURED_BASELINES[4]),
    derive_budget(MEASURED_BASELINES[5]),
    derive_budget(MEASURED_BASELINES[6]),
    derive_budget(MEASURED_BASELINES[7]),
    derive_budget(MEASURED_BASELINES[8]),
    derive_budget(MEASURED_BASELINES[9]),
    derive_budget(MEASURED_BASELINES[10]),
    derive_budget(MEASURED_BASELINES[11]),
    derive_budget(MEASURED_BASELINES[12]),
];
