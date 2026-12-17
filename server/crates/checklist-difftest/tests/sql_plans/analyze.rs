use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::analyze_events::{check_unpruned_events, max_events_append_partitions};
use super::analyze_uuid::check_uuid_casts;

const LARGE_ROWS: f64 = 10_000.0;
const SORT_HASH_ROWS: f64 = 50_000.0;

#[derive(Clone, Debug)]
pub(super) struct PlanFlag {
    pub(super) rule: &'static str,
    pub(super) detail: String,
}

#[derive(Default)]
pub(super) struct CatalogMeta {
    pub(super) tuples: BTreeMap<String, f64>,
    pub(super) distinct: BTreeMap<(String, String), f64>,
    pub(super) uuid_cols: BTreeSet<(String, String)>,
}

impl CatalogMeta {
    pub(super) fn from_stats(stats_json: &Value, uuid_cols: BTreeSet<(String, String)>) -> Self {
        let mut tuples: BTreeMap<String, f64> = BTreeMap::new();
        let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for rel in stats_json["relations"].as_array().into_iter().flatten() {
            record_relation(rel, &mut tuples, &mut children);
        }
        for (parent, kids) in &children {
            let total: f64 = kids.iter().filter_map(|k| tuples.get(k)).sum();
            tuples.insert(parent.clone(), total);
        }
        let mut distinct = BTreeMap::new();
        for stat in stats_json["stats"].as_array().into_iter().flatten() {
            record_distinct(stat, &children, &mut distinct);
        }
        Self {
            tuples,
            distinct,
            uuid_cols,
        }
    }

    fn ndistinct(&self, rel: &str, col: &str, tuples: f64) -> Option<f64> {
        let raw = *self.distinct.get(&(rel.to_owned(), col.to_owned()))?;
        if raw == 0.0 {
            return None;
        }
        let val = if raw < 0.0 {
            -raw * tuples.max(1.0)
        } else {
            raw
        };
        Some(val.max(1.0))
    }
}

fn record_relation(
    rel: &Value,
    tuples: &mut BTreeMap<String, f64>,
    children: &mut BTreeMap<String, Vec<String>>,
) {
    let Some(name) = rel["rel"].as_str() else {
        return;
    };
    let count = rel["tuples"].as_f64().unwrap_or(0.0).max(0.0);
    tuples.insert(name.to_owned(), count);
    if let Some(parent) = rel["parent"].as_str() {
        children
            .entry(parent.to_owned())
            .or_default()
            .push(name.to_owned());
    }
}

fn record_distinct(
    stat: &Value,
    children: &BTreeMap<String, Vec<String>>,
    out: &mut BTreeMap<(String, String), f64>,
) {
    let (Some(rel), Some(col), Some(nd)) = (
        stat["rel"].as_str(),
        stat["col"].as_str(),
        stat["n_distinct"].as_f64(),
    ) else {
        return;
    };
    let inherited = stat["inherited"].as_bool().unwrap_or(false);
    if inherited && !children.contains_key(rel) {
        return;
    }
    out.insert((rel.to_owned(), col.to_owned()), nd);
}

pub(super) struct Analysis {
    pub(super) flags: Vec<PlanFlag>,
    pub(super) worst_cost: f64,
}

pub(super) fn analyze_plan(
    plan: &Value,
    meta: &CatalogMeta,
    check_unpruned: bool,
    custom_plan: Option<&Value>,
) -> Analysis {
    let custom_max_events = custom_plan.map(max_events_append_partitions);
    let mut ctx = WalkCtx {
        meta,
        check_unpruned,
        custom_max_events,
        flags: Vec::new(),
        worst_cost: 0.0,
    };
    walk(plan, None, &mut ctx);
    let top = plan["Total Cost"].as_f64().unwrap_or(0.0);
    if ctx.worst_cost > 1_000.0 && ctx.worst_cost > 50.0 * top.max(1.0) {
        ctx.flags.push(PlanFlag {
            rule: "limit_hope",
            detail: format!(
                "top cost {top:.1} but worst child costs {:.1}",
                ctx.worst_cost
            ),
        });
    }
    Analysis {
        flags: ctx.flags,
        worst_cost: ctx.worst_cost,
    }
}

struct WalkCtx<'a> {
    meta: &'a CatalogMeta,
    check_unpruned: bool,
    custom_max_events: Option<usize>,
    flags: Vec<PlanFlag>,
    worst_cost: f64,
}

fn walk(node: &Value, parent: Option<&Value>, ctx: &mut WalkCtx<'_>) {
    visit(node, parent, ctx);
    if let Some(plans) = node["Plans"].as_array() {
        for child in plans {
            walk(child, Some(node), ctx);
        }
    }
}

fn visit(node: &Value, parent: Option<&Value>, ctx: &mut WalkCtx<'_>) {
    let nt = node["Node Type"].as_str().unwrap_or("");
    let rel = node["Relation Name"].as_str();
    let tuples = rel
        .and_then(|r| ctx.meta.tuples.get(r).copied())
        .unwrap_or(0.0);
    let cost = node["Total Cost"].as_f64().unwrap_or(0.0);
    ctx.worst_cost = ctx.worst_cost.max(cost);

    check_seq_scans(node, parent, (nt, rel, tuples), ctx);
    check_uuid_casts(node, parent, &ctx.meta.uuid_cols, &mut ctx.flags);
    check_index_scans(node, (nt, rel, tuples), ctx);
    check_append_and_memory(node, nt, ctx);
}

fn check_seq_scans(
    node: &Value,
    parent: Option<&Value>,
    info: (&str, Option<&str>, f64),
    ctx: &mut WalkCtx<'_>,
) {
    let (nt, rel, tuples) = info;
    if nt != "Seq Scan" {
        return;
    }
    let rel_name = rel.unwrap_or("?");
    let rel_kind = node["Parent Relationship"].as_str().unwrap_or("");
    if tuples > 1_000.0 && rel_kind == "SubPlan" {
        ctx.flags.push(PlanFlag {
            rule: "correlated_subplan_seq",
            detail: format!("SubPlan Seq Scan {rel_name} ({tuples:.0} rows)"),
        });
    }
    if tuples > LARGE_ROWS {
        let filt = node["Filter"].as_str().unwrap_or("");
        ctx.flags.push(PlanFlag {
            rule: "seq_scan_large",
            detail: format!("Seq Scan {rel_name} ({tuples:.0} rows) {filt}"),
        });
        return;
    }
    let parent_nl = parent.is_some_and(|p| p["Node Type"].as_str() == Some("Nested Loop"));
    if tuples > 1_000.0 && parent_nl && rel_kind == "Inner" {
        ctx.flags.push(PlanFlag {
            rule: "nested_seq_inner",
            detail: format!("Nested Loop inner Seq Scan {rel_name} ({tuples:.0} rows)"),
        });
    }
}

fn check_index_scans(node: &Value, info: (&str, Option<&str>, f64), ctx: &mut WalkCtx<'_>) {
    let (nt, rel, tuples) = info;
    if tuples <= LARGE_ROWS || !matches!(nt, "Index Scan" | "Index Only Scan" | "Bitmap Heap Scan")
    {
        return;
    }
    let Some(filter) = node["Filter"].as_str() else {
        return;
    };
    let node_cost = node["Total Cost"].as_f64().unwrap_or(0.0);
    let plan_rows = node["Plan Rows"].as_f64().unwrap_or(0.0);
    if node_cost < 150.0 && plan_rows < 1_000.0 {
        return;
    }
    let rel_name = rel.unwrap_or("?");
    let idx_name = node["Index Name"].as_str().unwrap_or("");
    let cond = node["Index Cond"]
        .as_str()
        .or_else(|| node["Recheck Cond"].as_str());
    if cond.is_none() && nt != "Bitmap Heap Scan" {
        ctx.flags.push(PlanFlag {
            rule: "ordered_index_walk_filter",
            detail: format!("{nt} {idx_name} on {rel_name} ({tuples:.0} rows), Filter {filter}"),
        });
        return;
    }
    let reached = estimate_cond_rows(cond.unwrap_or(""), rel_name, tuples, ctx.meta);
    if reached > LARGE_ROWS {
        ctx.flags.push(PlanFlag {
            rule: "index_filter_heavy",
            detail: format!(
                "{nt} {idx_name} on {rel_name}: cond reaches ~{reached:.0}/{tuples:.0}, Filter {filter}"
            ),
        });
    }
}

fn estimate_cond_rows(cond: &str, rel: &str, tuples: f64, meta: &CatalogMeta) -> f64 {
    let mut sel = 1.0_f64;
    let mut seen = BTreeSet::new();
    for clause in cond.split(" AND ") {
        let Some((col, op, any_op)) = parse_cond_clause(clause) else {
            continue;
        };
        if !seen.insert(col) {
            continue;
        }
        sel *= clause_selectivity(col, op, any_op, rel, (tuples, meta));
    }
    (tuples * sel).max(1.0)
}

fn parse_cond_clause(clause: &str) -> Option<(&str, &str, bool)> {
    let cleaned = clause.trim().trim_start_matches('(');
    let end = cleaned
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(cleaned.len());
    let col = &cleaned[..end];
    if col.is_empty()
        || matches!(
            col,
            "text" | "uuid" | "bigint" | "integer" | "jsonb" | "bytea" | "boolean" | "numeric"
        )
    {
        return None;
    }
    let rest = cleaned[end..].trim_start();
    let op = ["<=", ">=", "=", "<", ">"]
        .into_iter()
        .find(|o| rest.contains(o))?;
    let any_op = rest.contains("ANY (") || rest.contains("ANY(");
    Some((col, op, any_op))
}

fn clause_selectivity(
    col: &str,
    op: &str,
    any_op: bool,
    rel: &str,
    stats: (f64, &CatalogMeta),
) -> f64 {
    let (tuples, meta) = stats;
    if op != "=" {
        return 0.33;
    }
    match meta.ndistinct(rel, col, tuples) {
        Some(nd) => ((if any_op { 10.0 } else { 1.0 }) / nd).min(1.0),
        None => 0.005,
    }
}

fn check_append_and_memory(node: &Value, nt: &str, ctx: &mut WalkCtx<'_>) {
    if ctx.check_unpruned {
        check_unpruned_events(node, nt, ctx.custom_max_events, &mut ctx.flags);
    }
    let rows = node["Plan Rows"].as_f64().unwrap_or(0.0);
    if nt == "Sort" && rows > SORT_HASH_ROWS {
        ctx.flags.push(PlanFlag {
            rule: "large_sort",
            detail: format!("Sort ~{rows:.0} rows"),
        });
    }
    if nt == "Hash" && rows > SORT_HASH_ROWS {
        ctx.flags.push(PlanFlag {
            rule: "large_hash",
            detail: format!("Hash ~{rows:.0} rows"),
        });
    }
}
