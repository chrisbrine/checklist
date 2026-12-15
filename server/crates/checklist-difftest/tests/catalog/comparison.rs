use exceptions::evolution::{self, Source};

fn compare_swift_catalog(role: &str, rust: &BTreeMap<String, Value>, swift: &Value) -> usize {
    compare_source(role, rust, swift, Source::Broker)
}

fn compare_source(
    role: &str,
    rust: &BTreeMap<String, Value>,
    swift: &Value,
    source: Source,
) -> usize {
    let mut baseline = BTreeMap::new();
    assert!(
        append_tools(&mut baseline, swift).is_null(),
        "{role} Swift catalog must be complete"
    );
    check_model_visibility(role, &baseline, rust);
    let mut differences = Vec::new();
    let names: BTreeSet<_> = rust.keys().chain(baseline.keys()).collect();
    for name in names {
        catalog_differences(
            name,
            "",
            baseline.get(name),
            rust.get(name),
            &mut differences,
        );
    }
    let audited = evolution::verify(source, role, &baseline, rust);
    let mut unexplained = 0;
    for difference @ (name, path, old, new) in &differences {
        let reason = audited
            .get(&(*name, path.as_str()))
            .copied()
            .or_else(|| exceptions::reason(role, difference, rust.get(*name)));
        unexplained += usize::from(reason.is_none());
        let difference = json!({
            "scope":role,"tool":name,"field":if path.is_empty() { "/" } else { path },
            "swift_present":old.is_some(),"rust_present":new.is_some(),
            "swift":old,"rust":new,"reason":reason,
        });
        println!("CATALOG_DIFF {difference}");
    }
    println!(
        "CATALOG_SUMMARY {role} swift={} rust={} differences={} unexplained={unexplained}",
        baseline.len(),
        rust.len(),
        differences.len()
    );
    unexplained
}

fn check_model_visibility(
    role: &str,
    baseline: &BTreeMap<String, Value>,
    rust: &BTreeMap<String, Value>,
) {
    for hook in PRIVATE_HOOKS {
        assert!(
            !baseline.contains_key(*hook),
            "{role} Swift catalog exposes {hook}"
        );
        assert!(
            !rust.contains_key(*hook),
            "{role} Rust catalog exposes {hook}"
        );
    }
    for name in OWNER_ONLY {
        assert!(
            !rust.contains_key(*name),
            "{role} model catalog exposes owner tool {name}"
        );
    }
}

type CatalogDifference<'a> = (&'a str, String, Option<&'a Value>, Option<&'a Value>);

fn catalog_differences<'a>(
    tool: &'a str,
    pointer: &str,
    old: Option<&'a Value>,
    new: Option<&'a Value>,
    differences: &mut Vec<CatalogDifference<'a>>,
) {
    if old == new {
        return;
    }
    if let (Some(old), Some(new)) = (
        old.and_then(Value::as_object),
        new.and_then(Value::as_object),
    ) {
        let keys: BTreeSet<_> = old.keys().chain(new.keys()).collect();
        for key in keys {
            let key_pointer = key.replace('~', "~0").replace('/', "~1");
            catalog_differences(
                tool,
                &format!("{pointer}/{key_pointer}"),
                old.get(key),
                new.get(key),
                differences,
            );
        }
    } else {
        differences.push((tool, pointer.to_owned(), old, new));
    }
}

fn assert_catalogs(role: &str, rust: &BTreeMap<String, Value>, baseline: &BTreeMap<String, Value>) {
    assert_eq!(
        rust.keys().collect::<Vec<_>>(),
        baseline.keys().collect::<Vec<_>>(),
        "{role} catalog tool names"
    );
    for (name, tool) in rust {
        assert_eq!(
            tool, &baseline[name],
            "{role}/{name} catalog definition differs"
        );
    }
}

fn swift_catalog() -> Option<Value> {
    crate::assembly::reference::read("catalog.json").map(|receipt| {
        let candidate = std::env::var("CHECKLIST_3I_CANDIDATE").expect("catalog candidate");
        assert_eq!(
            receipt["candidate"], candidate,
            "Swift shim capture candidate"
        );
        assert_eq!(
            receipt["transport"], "swift-mcp-bridge-in-process",
            "catalog must come from the legacy Swift Bridge"
        );
        let states = receipt["states"]
            .as_object()
            .expect("recorded Swift catalog states");
        for state in ["disconnected", "setup", "enrolled", "reviewer"] {
            let capture = states
                .get(state)
                .unwrap_or_else(|| panic!("Swift shim did not capture {state}"));
            assert_eq!(
                capture["connection_state"], state,
                "verified Swift shim state"
            );
            assert!(
                capture["tools_list"]["result"]["tools"].is_array(),
                "{state} Swift tools/list reply"
            );
        }
        receipt["states"].clone()
    })
}

#[test]
#[ignore = "requires a registry snapshot and the recorded Swift catalog"]
fn in_process_catalog_matches_recorded_swift() {
    let path = std::env::var_os("CHECKLIST_CATALOG_IN_PROCESS").expect("registry snapshot path");
    let log = std::fs::read_to_string(path).expect("registry snapshot log");
    let line = log
        .lines()
        .find_map(|line| line.strip_prefix("CATALOG_FAMILY_SNAPSHOT "))
        .expect("in-process snapshot");
    let tools: Vec<Value> = serde_json::from_str(line).expect("registry snapshot definitions");
    let swift = swift_catalog().expect("recorded Swift catalog");
    let mut unexplained = 0;
    for (scope, roles, baseline) in [
        ("enrolled", &["worker"][..], "enrolled"),
        ("reviewer", &["reviewer"][..], "reviewer"),
        ("combined", &["worker", "reviewer"][..], "enrolled"),
    ] {
        let rust = in_process_scope(&tools, roles);
        unexplained += compare_source(
            scope,
            &rust,
            &swift[baseline]["tools_list"],
            Source::Registry,
        );
    }
    assert_eq!(unexplained, 0, "unexplained in-process catalog rows");
}

fn in_process_scope(tools: &[Value], roles: &[&str]) -> BTreeMap<String, Value> {
    tools
        .iter()
        .filter_map(|tool| {
            let name = tool["name"].as_str().expect("registered tool name");
            let granted = tool["roles"].as_array().expect("registered tool roles");
            if name != "service_info" && !granted.iter().any(|role| roles.iter().any(|r| role == r))
            {
                return None;
            }
            let mut tool = tool.clone();
            tool.as_object_mut().unwrap().remove("roles");
            let admitted = tool["annotations"]["readOnlyHint"] == false;
            let schema = &mut tool["inputSchema"];
            if admitted && let Some(command_id) = schema["properties"].get_mut("command_id") {
                command_id["description"] = json!(exceptions::BROKER_COMMAND_ID);
                if let Some(required) = schema["required"].as_array_mut() {
                    required.retain(|key| key != "command_id");
                }
            }
            Some((name.to_owned(), tool))
        })
        .collect()
}
