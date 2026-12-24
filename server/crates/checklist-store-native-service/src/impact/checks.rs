//! Modular build/test check recommendations (`work_impact_preview`).

mod uncertain;

use super::db::LoadedImpact;
use super::model::{CONFIRMED_OVERLAP, INFERRED_RISK, project_source_ref};
use super::paths::{ProposedPath, extract_crate_name};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const SURFACE_SPECS: &str = "\
apps/macos/|macos:check|macos_modular_check|./apps/macos/scripts/check.sh|macOS client
apps/web/|web:tests|web_unit_tests|node --test apps/web/*.test.js|private web client
skills/checklist/|skills:references|skill_reference_check|python3 scripts/skill_references.py|Checklist skill docs
docs/agents/|quality:agents-md|agents_md_budget|/shared/quality/fleet-quality agents-md|agent instruction docs
server/scripts/|scripts:affected|script_tests|cd server && ./scripts/affected.sh --mode check|server scripts
scripts/|scripts:affected|script_tests|cd server && ./scripts/affected.sh --mode check|repository scripts";

struct CheckSpec {
    target: String,
    kind: String,
    command_hint: String,
    confidence: &'static str,
    reason: String,
    matched_paths: BTreeSet<String>,
    source_ref: Value,
}

pub(crate) struct CheckPlan {
    pub(crate) recommended_checks: Vec<Value>,
    pub(crate) uncertain_coverage: Vec<Value>,
}

struct CheckCollector<'a> {
    specs: BTreeMap<String, CheckSpec>,
    src: &'a Value,
}

impl CheckCollector<'_> {
    fn add(&mut self, target: &str, kind: &str, cmd: &str, why: &str, rel: &str) {
        self.add_ref(target, (kind, cmd), (CONFIRMED_OVERLAP, why), rel, self.src);
    }

    fn add_ref(
        &mut self,
        target: &str,
        (kind, cmd): (&str, &str),
        (conf, why): (&'static str, &str),
        matched: &str,
        src: &Value,
    ) {
        let entry = self
            .specs
            .entry(target.to_owned())
            .or_insert_with(|| CheckSpec {
                target: target.to_owned(),
                kind: kind.to_owned(),
                command_hint: cmd.to_owned(),
                confidence: conf,
                reason: why.to_owned(),
                matched_paths: BTreeSet::new(),
                source_ref: src.clone(),
            });
        entry.matched_paths.insert(matched.to_owned());
    }
}

pub(crate) fn plan_checks(
    project: &str,
    paths: &[ProposedPath],
    loaded: &LoadedImpact,
    carried_checks: &[Value],
    uncertain_inputs: (&[Value], &[Value], &[Value]),
) -> CheckPlan {
    let src = project_source_ref(project, loaded.header.revision);
    let mut col = CheckCollector {
        specs: BTreeMap::new(),
        src: &src,
    };
    let mut mapped = BTreeSet::new();
    for p in paths {
        if map_static_checks(&p.relative, &mut col) {
            mapped.insert(p.relative.clone());
        }
    }
    add_recorded_manifest_checks(carried_checks, &mut col);
    let uncertain_coverage = uncertain::build_uncertain_coverage(
        paths,
        (&mapped, !carried_checks.is_empty()),
        uncertain_inputs,
        loaded.pool_truncated,
        &src,
    );
    let recommended_checks = col.specs.into_values().map(format_spec).collect();
    CheckPlan {
        recommended_checks,
        uncertain_coverage,
    }
}

fn map_static_checks(rel: &str, col: &mut CheckCollector<'_>) -> bool {
    let mut mapped = false;
    if let Some(krate) = extract_crate_name(rel) {
        mapped = true;
        add_rust_crate_checks(rel, &krate, col);
    }
    if rel.ends_with(".sql") || rel.starts_with("server/sql/") || rel.contains("/migrations/") {
        mapped = true;
        let cmd = "cd server && ./scripts/update-sql-catalog.sh && cargo test --locked -p checklist-difftest --test sql_plans";
        let why = format!("SQL path {rel} affects the CL-691 SQL plan build guard.");
        col.add("sql_plans", "sql_plan_guard", cmd, &why, rel);
    }
    mapped | map_non_rust_surface(rel, col)
}

fn add_rust_crate_checks(rel: &str, krate: &str, col: &mut CheckCollector<'_>) {
    if krate == "checklist-difftest"
        && let Some(t) = difftest_target_name(rel)
    {
        let cmd = format!(
            "cd server && cargo test --locked -p checklist-difftest --features assembled-3i --test {t}"
        );
        let why = format!("Path {rel} belongs to integration test target {t}.");
        col.add(
            &format!("difftest:{t}"),
            "rust_integration_test",
            &cmd,
            &why,
            rel,
        );
    } else {
        let cmd = format!("cd server && cargo test --locked -p {krate} --lib");
        let why = format!("Path {rel} belongs to Rust crate {krate}.");
        col.add(
            &format!("rust_crate:{krate}"),
            "rust_crate_unit_tests",
            &cmd,
            &why,
            rel,
        );
    }
    if matches!(
        krate,
        "checklist-wire" | "checklist-api-registry" | "checklist-client-transport"
    ) {
        let cmd = "cd server && cargo test --locked -p checklist-api-registry --lib && cargo test --locked -p checklist-difftest --features assembled-3i --test catalog --no-run";
        let why = format!("Path {rel} touches MCP wire/registry contract crate {krate}.");
        col.add("contract:catalog", "mcp_catalog_contract", cmd, &why, rel);
    }
    if krate == "checklist-web-core" {
        let cmd = "cd server && cargo check --locked -p checklist-web-core --target wasm32-unknown-unknown && bash apps/web/build.sh";
        let why = format!("Path {rel} modifies Wasm decoder crate checklist-web-core.");
        col.add("wasm:checklist-web-core", "wasm_check", cmd, &why, rel);
    }
}

fn map_non_rust_surface(rel: &str, col: &mut CheckCollector<'_>) -> bool {
    for line in SURFACE_SPECS.lines() {
        let mut cols = line.split('|');
        let (Some(pfx), Some(tgt), Some(kind), Some(cmd), Some(lbl)) = (
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
        ) else {
            continue;
        };
        if rel.starts_with(pfx) {
            let why = format!("Path {rel} belongs to {lbl}.");
            col.add(tgt, kind, cmd, &why, rel);
            return true;
        }
    }
    if rel == "AGENTS.md" || rel == "CLAUDE.md" || rel.ends_with("/SKILL.md") {
        let cmd = "/shared/quality/fleet-quality agents-md";
        let why = format!("Path {rel} is an agent instruction file subject to agents-md budgets.");
        col.add("quality:agents-md", "agents_md_budget", cmd, &why, rel);
        return true;
    }
    false
}

fn difftest_target_name(rel: &str) -> Option<&str> {
    let first = rel
        .split("/checklist-difftest/tests/")
        .nth(1)?
        .split('/')
        .next()?;
    let stem = first.strip_suffix(".rs").unwrap_or(first);
    (!stem.is_empty()).then_some(stem)
}

fn add_recorded_manifest_checks(carried: &[Value], col: &mut CheckCollector<'_>) {
    for c in carried {
        let Some(name) = c["check_name"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let conf = if c["confidence"] == CONFIRMED_OVERLAP {
            CONFIRMED_OVERLAP
        } else {
            INFERRED_RISK
        };
        let tkey = c["key"].as_str().unwrap_or("ticket");
        let why = format!("Carried passing check '{name}' on {tkey} may be affected; rerun.");
        let tgt = format!("recorded_check:{name}");
        let cmd = format!("Rerun '{name}'");
        col.add_ref(
            &tgt,
            ("recorded_carried_check", &cmd),
            (conf, &why),
            tkey,
            &c["source_ref"],
        );
    }
}

fn format_spec(s: CheckSpec) -> Value {
    let paths: Vec<String> = s.matched_paths.into_iter().collect();
    json!({
        "target": s.target, "kind": s.kind, "command_hint": s.command_hint,
        "executed": false, "confidence": s.confidence, "reason": s.reason,
        "basis": {"kind": s.kind, "matched_paths": paths}, "source_ref": s.source_ref
    })
}
