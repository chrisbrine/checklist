//! Keyset watermark and section completeness aggregation for `my_work` (CL-721, CL-1006).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub const QUEUE_NAMES: [&str; 7] = [
    "answered_requests",
    "blocked_coworkers",
    "returned_reviews",
    "failed_cleanups",
    "planned_assignments",
    "eligible_reviews",
    "eligible_suggestions",
];

#[derive(Clone, Debug)]
pub struct ProjectMeta {
    pub id: String,
    pub key_prefix: String,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct PagedValues {
    pub items: Vec<Value>,
    pub has_more: bool,
    pub next_key: Option<SectionKey>,
}

impl PagedValues {
    pub fn from_keyed(mut rows: Vec<(SectionKey, Value)>, lim: i64) -> Self {
        let has_more = rows.len() as i64 > lim;
        rows.truncate(lim as usize);
        let next_key = has_more.then(|| rows.last().map(|r| r.0.clone())).flatten();
        let items = rows.into_iter().map(|r| r.1).collect();
        Self {
            items,
            has_more,
            next_key,
        }
    }

    pub fn plain(items: Vec<Value>) -> Self {
        Self {
            items,
            has_more: false,
            next_key: None,
        }
    }
}

/// Stable keyset watermark `(prio, int, ts_nanos, flag, text, id)` for SQL-backed `my_work` sections.
#[derive(Clone, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
pub struct SectionKey(
    pub Option<i32>,
    pub Option<i64>,
    pub Option<i128>,
    pub Option<bool>,
    pub Option<String>,
    pub String,
);

#[derive(Clone, Debug, Default)]
pub struct SectionMeta {
    pub returned: usize,
    pub count: usize,
    pub is_lower_bound: bool,
    pub has_more: bool,
    local_more: bool,
    pub next: Option<(String, Value)>,
}

impl SectionMeta {
    pub fn new(
        (returned, count): (usize, usize),
        (is_lower_bound, has_more, local_more): (bool, bool, bool),
        next: Option<(String, Value)>,
    ) -> Self {
        Self {
            returned,
            count,
            is_lower_bound,
            has_more,
            local_more,
            next,
        }
    }
    pub fn cursor(&self) -> Option<&str> {
        self.next.as_ref().map(|(t, _)| t.as_str())
    }
    pub fn action(&self) -> Option<&Value> {
        self.next.as_ref().map(|(_, a)| a)
    }
    pub fn to_json(&self) -> Value {
        json!({
            "returned": self.returned, "count": self.count, "exact": !self.is_lower_bound,
            "is_lower_bound": self.is_lower_bound, "has_more": self.has_more,
            "next_cursor": self.cursor(), "continuation": self.action(),
        })
    }
}

pub fn combine_attn(
    ret: usize,
    list: &[&SectionMeta],
    fb: Option<&(String, Value)>,
) -> SectionMeta {
    let pick = list
        .iter()
        .find(|m| m.local_more)
        .or_else(|| list.iter().find(|m| m.next.is_some()));
    let next = pick.and_then(|m| m.next.clone()).or_else(|| fb.cloned());
    let cnt = list.iter().map(|m| m.count).sum();
    let lb = list.iter().any(|m| m.is_lower_bound);
    let hm = list.iter().any(|m| m.has_more);
    let lm = list.iter().any(|m| m.local_more);
    SectionMeta::new((ret, cnt), (lb, hm, lm), next)
}

pub fn collect_lbs(
    (attn_lb, od_lb, owed_lb): (bool, bool, bool),
    pm: &[(&'static str, SectionMeta)],
    qb: bool,
) -> Vec<&'static str> {
    let head = [
        (attn_lb, "urgent_attention"),
        (od_lb, "owner_directions"),
        (owed_lb, "pending_replies_owed"),
    ];
    let mut out: Vec<_> = head
        .into_iter()
        .filter_map(|(f, k)| f.then_some(k))
        .collect();
    for (n, m) in pm {
        if !m.is_lower_bound {
            continue;
        }
        let name = if *n == "coordination" {
            "coordination_triages"
        } else {
            *n
        };
        out.push(name);
    }
    if qb {
        out.extend(["unread_messages_attention", "unread_messages_ordinary"]);
    }
    out
}

const NON_WORK: &[&str] = &[
    "ordinary_messages",
    "needs_attention",
    "outstanding_replies",
    "waits",
];

pub struct ScanStats {
    pub limit: i64,
    pub queued_scanned: usize,
    pub queued_truncated: bool,
    pub acked_scanned: usize,
    pub acked_truncated: bool,
    pub projects_truncated: bool,
}

pub fn build_completeness(
    stats: &ScanStats,
    sections: &[(&'static str, &SectionMeta)],
    lower_bounds: Vec<&'static str>,
    cont: Option<Value>,
) -> (Value, Value, (bool, bool), Option<Value>) {
    let unchecked = stats.queued_truncated || stats.acked_truncated || stats.projects_truncated;
    let (mut map, mut inc) = (Map::new(), Vec::new());
    for &(name, meta) in sections {
        map.insert(name.to_owned(), meta.to_json());
        if meta.has_more || meta.is_lower_bound {
            inc.push(name);
        }
    }
    let first = sections
        .iter()
        .find(|&&(n, m)| m.has_more && !NON_WORK.contains(&n));
    let work_cont = first.and_then(|&(_, m)| m.action().cloned());
    let qok = !unchecked && first.is_none();
    let comp = json!({
        "complete": inc.is_empty() && !unchecked, "queue_complete": qok,
        "urgent_candidates_unchecked": unchecked, "delivery_scan_limit": stats.limit,
        "queued_deliveries_scanned": stats.queued_scanned, "queued_scan_truncated": stats.queued_truncated,
        "acknowledged_deliveries_scanned": stats.acked_scanned, "acknowledged_scan_truncated": stats.acked_truncated,
        "projects_truncated": stats.projects_truncated, "incomplete_sections": inc,
        "lower_bound_counts": lower_bounds, "continuation": cont.or_else(|| work_cont.clone()),
    });
    (comp, Value::Object(map), (unchecked, qok), work_cont)
}
