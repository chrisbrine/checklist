//! Offline published-schema validation (`jsonschema`) and deterministic `context_versions`
//! byte/visibility verification for CL-730 packaged examples (runs without PG 19).

use super::docs::{
    PackagedExample, assert_doc_budgets_links_and_rules, find_example, load_context_reuse_examples,
    repo_root,
};
use checklist_domain::catalog_rules::{
    lift_top_level_combinators, publish_input_contract, validate_arguments,
};
use checklist_store_projects::context_versions::{self, TicketScope, VersionScope};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs};

pub(crate) fn run() {
    assert_doc_budgets_links_and_rules();
    let examples = load_context_reuse_examples();
    let schemas = load_published_schemas_from_server_defs();
    validate_packaged_examples(&examples, &schemas);
    assert_six_techniques_present(&examples);
    assert_negative_schema_rejections(&schemas);
    verify_offline_warm_visibility_and_bytes();
}

pub(crate) fn validate_packaged_examples(
    examples: &[PackagedExample],
    schemas: &BTreeMap<String, Value>,
) {
    for ex in examples {
        let schema = schemas
            .get(&ex.tool)
            .unwrap_or_else(|| panic!("{}:{}: unknown tool `{}`", ex.file, ex.line, ex.tool));
        assert!(
            ex.args.get("command_id").is_none(),
            "{}:{}: read example `{}` must omit command_id",
            ex.file,
            ex.line,
            ex.tool
        );
        validate_arguments(schema, &ex.args).unwrap_or_else(|e| {
            panic!(
                "{}:{}: catalog_rules rejected `{}`: {e}",
                ex.file, ex.line, ex.tool
            )
        });
        let validator = jsonschema::validator_for(schema)
            .unwrap_or_else(|e| panic!("invalid jsonschema for `{}`: {e}", ex.tool));
        assert!(
            validator.is_valid(&ex.args),
            "{}:{}: jsonschema rejected `{}` args={} errors={:?}",
            ex.file,
            ex.line,
            ex.tool,
            ex.args,
            validator.iter_errors(&ex.args).collect::<Vec<_>>()
        );
    }
}

fn load_published_schemas_from_server_defs() -> BTreeMap<String, Value> {
    let base = repo_root().join("server/crates/checklist-api-registry/src/registry/mcp/schema");
    let wire_text = fs::read_to_string(base.join("wire_definitions.json")).expect("wire defs");
    let mut defs: Vec<Value> = serde_json::from_str(&wire_text).expect("parse wire defs");
    let compat_src = fs::read_to_string(base.join("compatibility.rs")).expect("compat defs");
    let start = compat_src
        .find("r###\"[")
        .expect("compatibility JSON start")
        + "r###\"".len();
    let end = compat_src[start..]
        .find("]\"###;")
        .expect("compatibility JSON end")
        + 1;
    let compat_defs: Vec<Value> =
        serde_json::from_str(&compat_src[start..start + end]).expect("parse compat defs");
    defs.extend(compat_defs);

    let mut out = BTreeMap::new();
    for mut def in defs {
        let name = def["name"].as_str().expect("tool name").to_owned();
        let read_only = def["annotations"]["readOnlyHint"]
            .as_bool()
            .unwrap_or(false);
        publish_input_contract(&name, read_only, &mut def);
        lift_top_level_combinators(&name, &mut def);
        out.insert(name, def["inputSchema"].clone());
    }
    out
}

fn assert_six_techniques_present(examples: &[PackagedExample]) {
    find_example(examples, "task_context", "cold named read", |v| {
        v.get("task_id").is_some() && v.get("context_versions").is_none()
    });
    find_example(
        examples,
        "my_work",
        "scoped without unrelated suggestions",
        |v| v.get("project_id").is_some() && v["include_suggestions"] == false,
    );
    find_example(examples, "task_list", "selected fields", |v| {
        v["fields"].as_array().is_some_and(|arr| !arr.is_empty())
    });
    find_example(examples, "triage_list", "include_archived=false", |v| {
        v["include_archived"] == false
    });
    find_example(examples, "task_context", "warm context_versions", |v| {
        v["context_versions"].is_object()
    });
    find_example(
        examples,
        "triage_overview",
        "changed_only delta with since_cursor",
        |v| v["changed_only"] == true && v.get("since_cursor").is_some(),
    );
    find_example(examples, "changes_list", "cursor continuation", |v| {
        v.get("cursor").is_some() && v["start_from"] == "last_resume"
    });
}

fn assert_negative_schema_rejections(schemas: &BTreeMap<String, Value>) {
    let bad_cases = [
        (
            "task_context",
            json!({"project_id": "p", "task_id": "EX-1", "context_versions": {"extra": "v"}}),
        ),
        (
            "task_context",
            json!({"project_id": "p", "task_id": "EX-1", "command_id": "00000000-0000-4000-8000-000000000001"}),
        ),
        (
            "triage_list",
            json!({"project_id": "p", "include_archived": "false"}),
        ),
        (
            "changes_list",
            json!({"project_id": "p", "task_id": "EX-1", "start_from": "invalid_anchor"}),
        ),
    ];
    for (tool, bad_args) in bad_cases {
        let schema = &schemas[tool];
        let validator = jsonschema::validator_for(schema).expect("compile negative schema");
        assert!(
            !validator.is_valid(&bad_args),
            "expected `{tool}` schema to reject malformed args {bad_args}"
        );
    }
}

fn verify_offline_warm_visibility_and_bytes() {
    let key = [0x5a_u8; 32];
    let binding = json!(["inc-730", "sess-730", "sess-730", 1, 1, 1]);
    let scope = VersionScope {
        binding: &binding,
        key: &key,
        now: 1_766_500_000,
    };
    let ticket = TicketScope {
        project: "proj-cl730",
        kind: "work",
        tags: &[],
    };
    let project = sample_project_block();
    let mut cold_proj = project.clone();
    context_versions::apply(&scope, &ticket, &mut cold_proj, None).expect("cold versions");
    let versions = cold_proj["context_versions"].clone();
    let mut warm_proj = project;
    context_versions::apply(&scope, &ticket, &mut warm_proj, Some(&versions))
        .expect("warm versions");

    let cold_reply = sample_task_context(cold_proj);
    let warm_reply = sample_task_context(warm_proj);
    let cold_bytes = serde_json::to_vec(&cold_reply).expect("encode cold").len();
    let warm_bytes = serde_json::to_vec(&warm_reply).expect("encode warm").len();
    assert!(
        warm_bytes * 4 < cold_bytes,
        "warm task_context ({warm_bytes} B) should shrink sharply vs cold ({cold_bytes} B)"
    );
    assert_eq!(
        warm_reply["project"]["unchanged"],
        json!(["brief", "pinned_decisions", "policy"])
    );
    assert_eq!(
        warm_reply["unresolved_directions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(warm_reply["pending_requests"].as_array().unwrap().len(), 1);
    assert_eq!(
        warm_reply["unresolved_findings"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        warm_reply["evidence_measures"]["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn sample_project_block() -> Value {
    let pins: Vec<Value> = (1..=4)
        .map(|n| {
            json!({
                "id": format!("pin-{n}"),
                "title": format!("Pinned owner decision {n}"),
                "revision": 1,
                "origin": "human_ui",
                "task_kinds": [],
                "tag_ids": [],
                "body": "Owner workflow and review decision retained in project context. ".repeat(40)
            })
        })
        .collect();
    json!({
        "id": "proj-cl730",
        "name": "Checklist",
        "brief": "Project brief covering scoped reads, review gates, and evidence handling. ".repeat(35),
        "brief_revision": 2,
        "decisions_revision": 8,
        "pinned_decisions": pins,
        "policy": {
            "routing_preset": "shared",
            "allowed_providers": ["codex", "claude", "gemini"],
            "required_gates": ["review"],
            "task_kind_overrides": []
        }
    })
}

fn sample_task_context(project: Value) -> Value {
    json!({
        "project_id": "proj-cl730",
        "task": {"id": "t-1", "key": "EX-12", "title": "Scoped reads", "revision": 3},
        "project": project,
        "unresolved_directions": [{"id": "dir-1", "body": "Keep approvals visible"}],
        "pending_requests": [{"id": "req-1", "title": "Approve release", "blocking": true}],
        "unresolved_findings": [{"id": "find-1", "severity": "blocking", "description": "Check warm reads"}],
        "evidence_measures": {"snapshots": [{"id": "att-1", "name": "report.md"}]}
    })
}
