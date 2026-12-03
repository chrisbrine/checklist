fn compare_swift_catalog(
    role: &str,
    rust: &BTreeMap<String, Value>,
    swift: &Value,
    role_catalogs: &BTreeMap<&str, BTreeMap<String, Value>>,
) -> usize {
    let mut baseline = BTreeMap::new();
    assert!(
        append_tools(&mut baseline, swift).is_null(),
        "{role} Swift catalog must be complete"
    );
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
    let mut unexplained = 0;
    for (name, path, old, new) in &differences {
        let reason = catalog_difference_reason(role, name, path, *old, *new, role_catalogs);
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

fn catalog_difference_reason(
    role: &str,
    name: &str,
    path: &str,
    old: Option<&Value>,
    new: Option<&Value>,
    role_catalogs: &BTreeMap<&str, BTreeMap<String, Value>>,
) -> Option<&'static str> {
    if path.is_empty() && new.is_none() && OWNER_ONLY.contains(&name) {
        Some("owner actions use the signed owner HTTP route (server API authentication)")
    } else if path.is_empty()
        && new.is_none()
        && role_catalogs.values().any(|tools| tools.contains_key(name))
    {
        Some("the Rust catalog restricts this tool to another role (server API MCP scope)")
    } else if matches!(role, "enrolled" | "reviewer")
        && path == "/inputSchema/properties/command_id/description"
        && new.and_then(Value::as_str).is_some_and(|description| {
            description
                .starts_with("Omit for a new command so the broker can obtain a server-issued ID.")
        })
    {
        Some(
            "the Rust broker supplies a server-issued command ID for new writes (server command admission)",
        )
    } else if matches!(role, "enrolled" | "reviewer")
        && path == "/inputSchema/required"
        && let (Some(old), Some(new)) =
            (old.and_then(Value::as_array), new.and_then(Value::as_array))
    {
        required_schema_difference(old, new)
    } else {
        intended_catalog_change(role, name, path, old.is_some(), new.is_some())
    }
}

fn required_schema_difference(old: &[Value], new: &[Value]) -> Option<&'static str> {
    let old_required: BTreeSet<_> = old.iter().filter_map(Value::as_str).collect();
    let new_required: BTreeSet<_> = new.iter().filter_map(Value::as_str).collect();
    if old_required == new_required {
        Some("JSON Schema required properties are an unordered set")
    } else if old_required
        .difference(&new_required)
        .copied()
        .eq(["command_id"])
        && new_required.is_subset(&old_required)
    {
        Some(
            "the Rust broker supplies a server-issued command ID for new writes (server command admission)",
        )
    } else {
        None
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

fn intended_catalog_change(
    role: &str,
    name: &str,
    path: &str,
    swift: bool,
    rust: bool,
) -> Option<&'static str> {
    match (role, name, path, swift, rust) {
        ("disconnected" | "setup", "service_info", "/description", true, true) => Some(
            "legacy local bootstrap and Rust verified-machine setup use different connection guidance",
        ),
        ("enrolled" | "reviewer", "project_create", "", true, false) => Some(
            "the broker exposes first-project creation only in verified setup; the owner has a signed HTTP route",
        ),
        (_, "source_review_execute", "", true, false) => {
            Some("the server API retires the Swift source execution tool")
        }
        (_, "session_register", "", true, false) => {
            Some("session registration requires the machine-attested enrollment endpoint")
        }
        _ => None,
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
