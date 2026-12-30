//! CL-639: compact `triage_list` and `project_list` rows equal full rows, the published
//! schemas name the valid fields and levels, and the pinned fixture with long briefs and
//! dependencies shows the serialized byte reduction, with latency reported separately.
use super::seed::seed;
use super::tickets::{assert_contract, ids, list, restrict, rows, with};
use super::*;
use std::time::Instant;

const DELTAS: &str = include_str!("../../fixtures/catalog/contract-deltas.json");
const TRIAGE_FIELDS: [&str; 12] = [
    "id",
    "key",
    "revision",
    "name",
    "archived",
    "plan",
    "orchestrator",
    "status_name",
    "status_category",
    "member_count",
    "member_counts_by_status",
    "active_attention",
];
const CHOICE_FIELDS: [&str; 5] = ["id", "name", "key_prefix", "archived", "revision"];

fn assert_triage_rows(compact: &Value, full: &Value, named: &Value) {
    assert_eq!(compact["detail_level"], "compact", "{compact}");
    let (compact, full, named) = (
        rows(compact, "groups"),
        rows(full, "groups"),
        rows(named, "groups"),
    );
    assert_eq!(ids(compact), ids(full));
    for ((compact, full), named) in compact.iter().zip(full).zip(named) {
        assert_eq!(compact, &restrict(full, &TRIAGE_FIELDS), "{compact}");
        assert_eq!(named, compact, "{named}");
        assert!(full["members"].is_array() && compact.get("members").is_none());
    }
}

#[checklist_test_pg::pg_test]
async fn compact_triage_and_project_rows_match_full_rows() {
    let case = Case::new().await;
    let other = json!({"project_id":OTHER_PROJECT});
    triage_parity(&case, &other).await;
    let orchestrated = seed(&case).await;
    let base = json!({"project_id":PROJECT});
    let compact = triage_parity(&case, &with(&base, json!({"include_archived":true}))).await;
    assert_contract("triage_list", &compact);
    assert_eq!(rows(&compact, "groups").len(), 5, "{compact}");
    let active = rows(&compact, "groups")
        .iter()
        .find(|row| row["id"] == orchestrated.as_str())
        .unwrap();
    assert_eq!(
        active["orchestrator"]["session_id"],
        case.root.issuer_id.as_str(),
        "{active}"
    );
    assert_eq!(active["plan"], false);
    for filter in [
        json!({"triage_id":"cmp-t2"}),
        json!({"key":"cmp-t3"}),
        json!({"include_archived":false}),
    ] {
        triage_parity(&case, &with(&base, filter)).await;
    }
    project_parity(&case).await;
}

async fn triage_parity(case: &Case, args: &Value) -> Value {
    let compact = list(case, "triage_list", args.clone()).await;
    let full = list(
        case,
        "triage_list",
        with(args, json!({"detail_level":"full"})),
    )
    .await;
    let named = list(
        case,
        "triage_list",
        with(args, json!({"fields":TRIAGE_FIELDS})),
    )
    .await;
    assert_triage_rows(&compact, &full, &named);
    compact
}

async fn project_parity(case: &Case) {
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(OTHER_PROJECT)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    let resolved = list(case, "project_resolve", json!({})).await;
    let candidates = rows(&resolved, "candidates");
    for archived in [json!({}), json!({"include_archived":true})] {
        let compact = list(case, "project_list", archived.clone()).await;
        let full = list(
            case,
            "project_list",
            with(&archived, json!({"detail_level":"full"})),
        )
        .await;
        assert_contract("project_list", &compact);
        assert_eq!(
            ids(rows(&compact, "projects")),
            ids(rows(&full, "projects"))
        );
        for (choice, full) in rows(&compact, "projects")
            .iter()
            .zip(rows(&full, "projects"))
        {
            assert_eq!(
                restrict(choice, &CHOICE_FIELDS),
                restrict(full, &CHOICE_FIELDS)
            );
            let candidate = candidates
                .iter()
                .find(|row| row["id"] == choice["id"])
                .unwrap();
            assert_eq!(choice, candidate, "one project choice shape: {resolved}");
            assert!(full["pinned_decisions"].is_array() || full["id"] != PROJECT);
        }
    }
    let path = "/v1/queries/project_list?detail_level=compact&include_archived=true";
    let (status, owned) = case.get(&case.fixture.owner, path).await;
    assert_eq!(status, StatusCode::OK, "{owned}");
    assert!(
        rows(&owned["data"], "projects")
            .iter()
            .all(|row| row["access"] == "owner")
    );
}

#[checklist_test_pg::pg_test]
async fn list_schemas_name_the_valid_fields_and_levels() {
    let case = Case::new().await;
    seed(&case).await;
    let tools = case.tools().await;
    assert_audited_deltas(&tools);
    for tool in ["task_list", "triage_list", "project_list"] {
        let level = &tools[tool]["inputSchema"]["properties"]["detail_level"];
        assert_eq!(level["enum"], json!(["compact", "full"]), "{tool}");
        assert!(
            level["description"]
                .as_str()
                .unwrap()
                .contains("compact (the default)")
        );
    }
    let refused = |reply: &Value| -> Vec<String> {
        let names = reply["error"]["details"]["valid_fields"]
            .as_array()
            .unwrap();
        let mut names: Vec<_> = names
            .iter()
            .map(|name| name.as_str().unwrap().to_owned())
            .collect();
        names.sort();
        names
    };
    let bad = json!({"project_id":PROJECT,"fields":["no_such_field"]});
    let triage = refused(&list(&case, "triage_list", bad.clone()).await);
    let published = &tools["triage_list"]["inputSchema"]["properties"]["fields"]["items"]["enum"];
    assert_eq!(json!(triage), *published);
    let tickets = refused(&list(&case, "task_list", bad).await);
    let description = tools["task_list"]["inputSchema"]["properties"]["fields"]["description"]
        .as_str()
        .unwrap();
    let listed = description.split("Valid names: ").nth(1).unwrap();
    let listed: Vec<_> = listed
        .split(", and any key")
        .next()
        .unwrap()
        .split(", ")
        .collect();
    assert!(
        listed.windows(2).all(|pair| pair[0] < pair[1]),
        "{description}"
    );
    let stored = ["acceptance_revision"];
    for name in &tickets {
        assert!(
            listed.contains(&name.as_str()) || stored.contains(&name.as_str()),
            "{name}"
        );
    }
    assert!(
        listed
            .iter()
            .all(|name| tickets.contains(&(*name).to_owned()))
    );
}

/// The audited catalog changes of the three list tools are what MCP publishes. The
/// assembled catalog cases also compare their Swift side.
fn assert_audited_deltas(tools: &Value) {
    let deltas: Vec<Value> = serde_json::from_str(DELTAS).unwrap();
    let mut checked = 0;
    for delta in &deltas {
        let [tool] = delta["tools"].as_array().unwrap().as_slice() else {
            continue;
        };
        let tool = tool.as_str().unwrap();
        if !["task_list", "triage_list", "project_list"].contains(&tool) {
            continue;
        }
        let field = delta["field"].as_str().unwrap();
        assert_eq!(
            tools[tool].pointer(field),
            Some(&delta["rust"]),
            "{tool}{field}"
        );
        checked += 1;
    }
    // CL-638 replaced the per-tool description deltas with structural catalog rules.
    assert_eq!(
        checked, 7,
        "six CL-639 schema deltas and the include_archived delta"
    );
}

#[checklist_test_pg::pg_test]
async fn pinned_fixture_compact_lists_are_at_least_eighty_percent_smaller() {
    let case = Case::new().await;
    seed(&case).await;
    let mut report = Vec::new();
    for (tool, args) in [
        ("task_list", json!({"project_id":PROJECT,"limit":200})),
        (
            "triage_list",
            json!({"project_id":PROJECT,"include_archived":true}),
        ),
        ("project_list", json!({})),
    ] {
        let [compact, full] = measure(&case, tool, &args).await;
        let reduction = 1.0 - compact.0 as f64 / full.0 as f64;
        println!(
            "CL639_LIST {}",
            json!({"tool":tool,"full_bytes":full.0,"compact_bytes":compact.0,
                "reduction":(reduction * 1000.0).round() / 1000.0,"warmups":WARMUPS,"samples":SAMPLES,
                "full_ms":{"p50":full.1,"p95":full.2},"compact_ms":{"p50":compact.1,"p95":compact.2}})
        );
        report.push((tool, reduction));
    }
    for (tool, reduction) in report {
        assert!(reduction >= 0.80, "{tool} reduced only {reduction:.3}");
    }
}

/// Warm-up calls per level before timing.
const WARMUPS: usize = 5;
/// Timed calls per level; the p95 is the nearest-rank 95th percentile of these.
const SAMPLES: usize = 40;

/// Serialized reply bytes and p50 and p95 call time in milliseconds of the compact and the
/// full level. Both levels warm up first, then each round times them in alternating order,
/// so neither absorbs one-time statement preparation.
async fn measure(case: &Case, tool: &str, args: &Value) -> [(usize, f64, f64); 2] {
    let levels = [args.clone(), with(args, json!({"detail_level":"full"}))];
    let mut replies = Vec::new();
    for level in &levels {
        let reply = list(case, tool, level.clone()).await;
        assert!(reply.get("error").is_none(), "{tool}: {reply}");
        for _ in 1..WARMUPS {
            list(case, tool, level.clone()).await;
        }
        replies.push(reply);
    }
    let mut times = [Vec::new(), Vec::new()];
    for round in 0..SAMPLES {
        for index in [round % 2, 1 - round % 2] {
            let start = Instant::now();
            let again = list(case, tool, levels[index].clone()).await;
            times[index].push(start.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(
                rows(&again, tool_rows(tool)),
                rows(&replies[index], tool_rows(tool))
            );
        }
    }
    let [compact, full] = times;
    [summary(&replies[0], compact), summary(&replies[1], full)]
}

fn summary(reply: &Value, mut times: Vec<f64>) -> (usize, f64, f64) {
    times.sort_by(f64::total_cmp);
    let rank = |percent: usize| times[(percent * times.len()).div_ceil(100) - 1];
    let round = |ms: f64| (ms * 100.0).round() / 100.0;
    let bytes = serde_json::to_vec(reply).unwrap().len();
    (bytes, round(rank(50)), round(rank(95)))
}

fn tool_rows(tool: &str) -> &'static str {
    match tool {
        "task_list" => "tasks",
        "triage_list" => "groups",
        _ => "projects",
    }
}
