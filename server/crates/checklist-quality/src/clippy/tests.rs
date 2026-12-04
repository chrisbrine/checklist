use super::{Diagnostics, Input, findings, measure};
use crate::tree::{Source, Tree};
use std::collections::BTreeMap;
use std::path::Path;

#[test]
fn forced_rust_diagnostics_count_the_lint_across_the_file() {
    let path = "server/source.rs";
    let source = concat!(
        "#[expect(dead_code, reason = \"example\")]\n",
        "fn expected() {}\n",
        "fn unrelated() {}\n",
    );
    let tree = Tree {
        files: BTreeMap::from([(path.into(), Source::parse(path, source).unwrap())]),
    };
    let json = diagnostics(&[
        ("dead_code", "source.rs", 2),
        ("dead_code", "source.rs", 3),
        ("deprecated", "source.rs", 2),
        ("clippy::needless_return", "source.rs", 3),
    ]);
    let forced = findings(
        json.as_bytes(),
        &tree,
        Path::new("/checkout"),
        Input::Recorded,
    )
    .unwrap();
    let measured = crate::unique(forced, true);
    let values: Vec<_> = measured
        .iter()
        .map(|f| (f.rule.as_str(), f.value))
        .collect();
    assert_eq!(
        values,
        [
            ("rust-expect:clippy::needless_return", 1),
            ("rust-expect:dead_code", 2),
            ("rust-expect:deprecated", 1),
        ]
    );
    assert!(measured.iter().all(|f| f.subject == path));
}

#[test]
fn nested_function_diagnostic_counts_against_the_file_cap() {
    let path = "server/source.rs";
    let source = concat!(
        "#[expect(unused_variables, reason = \"example\")]\n",
        "fn outer() {\n",
        "    let direct = 1;\n",
        "    fn inner() {\n",
        "        let inherited = 2;\n",
        "    }\n",
        "    inner();\n",
        "}\n",
    );
    let tree = Tree {
        files: BTreeMap::from([(path.into(), Source::parse(path, source).unwrap())]),
    };
    let spans = [
        ("unused_variables", "source.rs", 3),
        ("unused_variables", "source.rs", 5),
    ];
    let cap = 1;
    for count in 1..=spans.len() {
        let json = diagnostics(&spans[..count]);
        let forced = findings(
            json.as_bytes(),
            &tree,
            Path::new("/checkout"),
            Input::Recorded,
        )
        .unwrap();
        let measured = crate::unique(forced, true);
        assert_eq!(measured.len(), 1);
        assert_eq!(measured[0].subject, path);
        assert_eq!(measured[0].value > cap, count > cap);
        assert_eq!(measured[0].value, count);
    }
}

#[test]
fn nested_expectations_through_closures_and_impls_fail_before_measurement() {
    let path = "server/source.rs";
    let source = concat!(
        "#[expect(unused_variables, reason = \"outer\")]\n",
        "fn outer() {\n",
        "    let _closure = || {\n",
        "        struct Worker;\n",
        "        impl Worker {\n",
        "            #[expect(unused_variables, reason = \"inner\")]\n",
        "            fn inner() { let own = 2; }\n",
        "        }\n",
        "    };\n",
        "}\n",
    );
    let Err(error) = Source::parse(path, source) else {
        panic!("nested expectations were accepted");
    };
    let message = error.to_string();
    assert!(message.contains("nested expectations for unused_variables"));
    assert!(message.contains("server/source.rs::outer::Worker::inner"));
}

fn diagnostic(code: &str, file: &str, lines: &[usize]) -> String {
    let spans: Vec<_> = lines
        .iter()
        .map(|line| {
            serde_json::json!({
                "file_name": file, "is_primary": true, "line_start": line, "column_start": 4
            })
        })
        .collect();
    serde_json::json!({
        "reason": "compiler-message",
        "package_id": "package-a",
        "message": {
            "code": {"code": code},
            "message": "rustc diagnostic",
            "spans": spans
        }
    })
    .to_string()
}

const FINISHED: &str = r#"{"reason":"build-finished","success":true}"#;

fn diagnostics(spans: &[(&str, &str, usize)]) -> String {
    spans
        .iter()
        .map(|(code, file, line)| diagnostic(code, file, &[*line]))
        .chain(std::iter::once(FINISHED.into()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn counts_a_diagnostic_once_per_file_even_with_multiple_primary_spans() {
    let path = "server/source.rs";
    let source = "#[expect(dead_code, reason = \"fixture\")]\nfn first() {}";
    let tree = Tree {
        files: BTreeMap::from([(path.into(), Source::parse(path, source).unwrap())]),
    };
    let combined = diagnostic("dead_code", "source.rs", &[2, 3]);
    let artifact = r#"{"reason":"compiler-artifact"}"#;
    let stream = [
        &combined,
        artifact,
        &combined,
        &diagnostic("dead_code", "source.rs", &[2]),
        FINISHED,
    ]
    .join("\n");
    let measured = findings(
        stream.as_bytes(),
        &tree,
        Path::new("/checkout"),
        Input::Recorded,
    )
    .unwrap();
    let totals = crate::unique(measured, true);
    assert_eq!(totals.len(), 1);
    assert_eq!(totals[0].value, 3);
}

#[test]
fn measures_complexity_and_other_diagnostic_counts() {
    assert_eq!(
        measure("clippy::needless_pass_by_value", "generic warning", 0).unwrap(),
        (1, 0)
    );
    assert_eq!(
        measure("clippy::too_many_arguments", "too many arguments (9/6)", 0).unwrap(),
        (9, 6)
    );
    assert_eq!(
        measure(
            "clippy::too_many_lines",
            "this function has too many lines (61/60)",
            0
        )
        .unwrap(),
        (61, 60)
    );
    assert_eq!(
        measure(
            "clippy::cognitive_complexity",
            "cognitive complexity of (18/15)",
            0
        )
        .unwrap(),
        (18, 15)
    );
    assert!(measure("clippy::cognitive_complexity", "malformed", 0).is_err());
    assert_eq!(
        measure("clippy::excessive_nesting", "too nested", 7).unwrap(),
        (7, 3)
    );
    assert_eq!(
        measure("clippy::excessive_nesting", "too nested", 4).unwrap(),
        (4, 3)
    );
}

#[test]
fn a_forced_diagnostic_without_a_workspace_file_fails() {
    let path = "server/source.rs";
    let tree = Tree {
        files: BTreeMap::from([(
            path.into(),
            Source::parse(
                path,
                "#[expect(dead_code, reason = \"fixture\")]\nfn run() {}",
            )
            .unwrap(),
        )]),
    };
    let json = diagnostics(&[("dead_code", "target/generated.rs", 2)]);
    let result = findings(
        json.as_bytes(),
        &tree,
        Path::new("/checkout"),
        Input::Recorded,
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("cannot map source")
    );
}

#[test]
fn raw_cargo_stream_counts_all_occurrences_of_the_same_target() {
    let path = "server/shared.rs";
    let tree = Tree {
        files: BTreeMap::from([(path.into(), Source::parse(path, "fn run() {}").unwrap())]),
    };
    let first = diagnostic("dead_code", "shared.rs", &[1]);
    let second = first.replace("package-a", "package-b");
    let json = [&first, &second, &first, &second, FINISHED].join("\n");
    let measured = findings(
        json.as_bytes(),
        &tree,
        Path::new("/checkout"),
        Input::Recorded,
    )
    .unwrap();
    let totals = crate::unique(measured, true);
    assert_eq!(totals[0].value, 2);
}

#[test]
fn rejects_collected_diagnostics_missing_an_invocation() {
    let path = "server/source.rs";
    let tree = Tree {
        files: BTreeMap::from([(path.into(), Source::parse(path, "fn run() {}").unwrap())]),
    };
    let json = diagnostics(&[("dead_code", "source.rs", 1)]);
    let error = findings(
        json.as_bytes(),
        &tree,
        Path::new("/checkout"),
        Input::Collected(&["package-a".into()].into()),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("no compiler invocation identity")
    );
}

#[test]
fn uses_the_lint_field_for_an_error_code() {
    let mut event: serde_json::Value =
        serde_json::from_str(&diagnostic("E0133", "source.rs", &[1])).unwrap();
    event["message"]["lint"] = "unsafe-op-in-unsafe-fn".into();
    event["message"]["checklist_invocation"] = "fixture".into();
    let stream = format!("{event}\n{FINISHED}\n");
    let counted = super::count_diagnostics(
        stream.as_bytes(),
        Input::Collected(&["package-a".into()].into()),
    )
    .unwrap();
    let lints: Vec<_> = counted.keys().map(|key| key.lint.as_str()).collect();
    assert_eq!(lints, ["unsafe_op_in_unsafe_fn"]);
}

#[test]
fn rejects_a_collected_warning_without_a_lint_name() {
    for code in [
        serde_json::json!({"code": "E0133"}),
        serde_json::Value::Null,
    ] {
        let mut event: serde_json::Value =
            serde_json::from_str(&diagnostic("dead_code", "source.rs", &[1])).unwrap();
        event["message"]["code"] = code;
        event["message"]["level"] = "warning".into();
        event["message"]["checklist_invocation"] = "fixture".into();
        let stream = format!("{event}\n{FINISHED}\n");
        let error = super::count_diagnostics(
            stream.as_bytes(),
            Input::Collected(&["package-a".into()].into()),
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("cannot identify the lint"));
    }
}

#[test]
fn ignores_diagnostics_replayed_from_dependencies() {
    let mut event: serde_json::Value =
        serde_json::from_str(&diagnostic("dead_code", "/outside/source.rs", &[1])).unwrap();
    for invocation in [serde_json::Value::Null, "cached".into()] {
        event["message"]["checklist_invocation"] = invocation;
        let stream = format!("{event}\n{FINISHED}\n");
        let counts = super::count_diagnostics(
            stream.as_bytes(),
            Input::Collected(&["workspace-member".into()].into()),
        )
        .unwrap();
        assert!(counts.is_empty());
    }
}

#[test]
fn merges_replays_across_profiles_and_counts_distinct_diagnostics() {
    let path = "server/source.rs";
    let tree = Tree {
        files: BTreeMap::from([(path.into(), Source::parse(path, "fn run() {}").unwrap())]),
    };
    let mut collected = Diagnostics::default();
    for (config, lines) in [("host:default", [1, 1]), ("host:assembled-3i", [1, 2])] {
        let spans = lines.map(|line| ("dead_code", "source.rs", line));
        collected
            .record(diagnostics(&spans).as_bytes(), Input::Recorded, config)
            .unwrap();
    }
    let measured = crate::unique(
        collected.findings(&tree, Path::new("/checkout")).unwrap(),
        true,
    );
    assert_eq!(measured.len(), 1);
    assert_eq!(measured[0].value, 3);
    assert_eq!(
        measured[0].compiler_configurations,
        ["host:default".into(), "host:assembled-3i".into()].into()
    );
}
