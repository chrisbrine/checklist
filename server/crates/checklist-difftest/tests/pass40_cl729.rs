//! Pass 40 (CL-729): Compiled runtime catalog drift, lookup, budget, and link checks
//! for the deterministically generated compact MCP tool index (`skills/checklist/references/tool-index*.md`).

mod pass40_cl729 {
    pub(super) mod audit;
    pub(super) mod catalog;
}

use checklist_domain::catalog_rules::ToolSet;
use pass40_cl729::{
    audit::{
        INDEX_FILE, LOOKUP_FILE, SECTION_FILES, audit_index_map, extract_md_links, load_index_files,
    },
    catalog::{
        CompiledTool, build_compiled_catalog, repo_root, verify_compiled_media_and_registry,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[test]
fn cl729_generated_tool_index_matches_compiled_catalog_and_broker_schemas() {
    let repo = repo_root();
    let refs_dir = repo.join("skills/checklist/references");
    let catalog = build_compiled_catalog(&repo);
    assert_eq!(catalog.len(), 176);
    verify_compiled_media_and_registry(&repo, &catalog);

    let files = load_index_files(&refs_dir);
    assert_eq!(files.len(), SECTION_FILES.len() + 2);
    let errors = audit_index_map(&files, &catalog, &refs_dir);
    assert!(
        errors.is_empty(),
        "tool-index drift detected:\n{}",
        errors.join("\n")
    );
}

const LOOKUP_SCENARIOS: &[(&str, &[&str])] = &[
    (
        "Service status",
        &["service_info", "project_resolve", "diagnostics_summary"],
    ),
    (
        "Handoffs",
        &[
            "work_handoff_prepare",
            "work_handoff_offer",
            "work_handoff_accept",
            "work_handoff",
        ],
    ),
    (
        "Waits",
        &[
            "work_wait_list",
            "work_wait_record",
            "wait_notice_prepare",
            "wait_notice_send",
        ],
    ),
    (
        "Preparation tools",
        &[
            "work_submit_prepare",
            "work_validate",
            "work_handoff_prepare",
            "review_prepare_assessment",
            "batch_prepare",
        ],
    ),
    (
        "Recovery",
        &[
            "work_resume",
            "command_status",
            "operation_wait",
            "work_takeover",
            "work_recover",
        ],
    ),
];

#[test]
fn cl729_demonstrates_bounded_lookup_on_names_only_and_searchable_hosts() {
    let repo = repo_root();
    let refs_dir = repo.join("skills/checklist/references");
    let catalog = build_compiled_catalog(&repo);
    let files = load_index_files(&refs_dir);
    let lookup = files.get(LOOKUP_FILE).expect("lookup guide");
    let hub = files.get(INDEX_FILE).expect("index hub");

    for phrase in [
        "Grants no authority",
        "current MCP discovery",
        "When a capability is absent",
    ] {
        assert!(
            lookup.contains(phrase) || hub.contains(phrase),
            "missing `{phrase}`"
        );
    }
    for &(scenario, targets) in LOOKUP_SCENARIOS {
        assert_scenario_lookup(scenario, targets, lookup, &files, &catalog);
    }
}

fn assert_scenario_lookup(
    scenario: &str,
    targets: &[&str],
    lookup: &str,
    files: &BTreeMap<String, String>,
    catalog: &BTreeMap<String, CompiledTool>,
) {
    let bare_names: BTreeSet<&str> = catalog.keys().map(String::as_str).collect();
    let row = lookup
        .lines()
        .find(|l| l.starts_with(&format!("| {scenario} |")))
        .expect(scenario);
    let section_body: String = extract_md_links(row)
        .into_iter()
        .filter_map(|link| files.get(&link).cloned())
        .collect::<Vec<_>>()
        .join("\n");
    let opens = targets
        .iter()
        .filter(|&&t| bare_names.contains(t) && section_body.contains(&format!("`{t}`")))
        .count();
    assert_eq!(opens, targets.len(), "names-only lookup failed: {scenario}");
    assert!(opens < catalog.len() / 15, "scanned too many schemas");
    for &tool in targets {
        let spec = &catalog[tool];
        assert!(
            spec.description
                .starts_with(&format!("{}: ", spec.tool_set.label())),
            "{tool}"
        );
        assert!(
            row.contains(&format!("`{tool}`")),
            "{scenario} lacks {tool}"
        );
    }
}

#[test]
fn cl729_negative_mutations_fail_drift_verification() {
    let repo = repo_root();
    let refs_dir = repo.join("skills/checklist/references");
    let catalog = build_compiled_catalog(&repo);
    let base = load_index_files(&refs_dir);
    assert_method_and_selector_mutations(&base, &catalog, &refs_dir);
    assert_unclassified_and_link_mutations(&base, &catalog, &refs_dir);
}

fn assert_method_and_selector_mutations(
    base: &BTreeMap<String, String>,
    catalog: &BTreeMap<String, CompiledTool>,
    refs_dir: &Path,
) {
    let mut missing = base.clone();
    let filtered = base["tool-index-work.md"]
        .lines()
        .filter(|l| !l.contains("`work_resume`"))
        .collect::<Vec<_>>()
        .join("\n");
    missing.insert("tool-index-work.md".into(), filtered);
    let errs = audit_index_map(&missing, catalog, refs_dir);
    assert!(
        errs.iter()
            .any(|e| e.contains("missing method `work_resume`"))
    );

    let mut renamed = base.clone();
    let swapped = base["tool-index-work.md"].replace("`work_resume`", "`work_resume_old`");
    renamed.insert("tool-index-work.md".into(), swapped);
    let errs = audit_index_map(&renamed, catalog, refs_dir);
    assert!(
        errs.iter()
            .any(|e| e.contains("renamed or unknown method `work_resume_old`"))
    );

    let mut bad_sel = base.clone();
    let altered = base["tool-index-work.md"].replace(
        "`project_id`, `expected_revision`, `task_id`",
        "`project_id`, `task_id`",
    );
    bad_sel.insert("tool-index-work.md".into(), altered);
    let errs = audit_index_map(&bad_sel, catalog, refs_dir);
    assert!(
        errs.iter()
            .any(|e| e.contains("changed required selectors for `work_claim`"))
    );
}

fn assert_unclassified_and_link_mutations(
    base: &BTreeMap<String, String>,
    catalog: &BTreeMap<String, CompiledTool>,
    refs_dir: &Path,
) {
    let mut extra_catalog = catalog.clone();
    extra_catalog.insert(
        "work_unclassified_probe".into(),
        CompiledTool {
            tool_set: ToolSet::Work,
            read_only: true,
            required: vec!["project_id".into()],
            description: "Work: Probe.".into(),
        },
    );
    let errs = audit_index_map(base, &extra_catalog, refs_dir);
    assert!(
        errs.iter()
            .any(|e| e.contains("missing method `work_unclassified_probe`"))
    );

    let mut broken = base.clone();
    let bad_hub = base[INDEX_FILE].replace("(tool-index-review.md)", "(missing.md)")
        + "\n[Esc](../../../AGENTS.md) [BadAnchor](work.md#no-such-heading)";
    broken.insert(INDEX_FILE.into(), bad_hub);
    let oversized = format!("{}\n{}", base["tool-index-review.md"], "x".repeat(3000));
    broken.insert("tool-index-review.md".into(), oversized);
    let errs = audit_index_map(&broken, catalog, refs_dir);
    assert!(
        errs.iter()
            .any(|e| e.contains("broken reference `missing.md`"))
    );
    assert!(
        errs.iter()
            .any(|e| e.contains("escapes skill package `../../../AGENTS.md`"))
    );
    assert!(
        errs.iter()
            .any(|e| e.contains("broken reference anchor `work.md#no-such-heading`"))
    );
    assert!(
        errs.iter()
            .any(|e| e.contains("does not link split section tool-index-review.md"))
    );
    assert!(errs.iter().any(|e| e.contains("exceeds 4096 B")));
}
