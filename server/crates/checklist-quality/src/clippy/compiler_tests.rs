use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use serde_json::{Value, json};

use super::{Input, findings};
use crate::tree::{Source, Tree};
use crate::unique;
use checklist_quality_compiler::flags;

const ROOT: &str = "/checkout";
const SOURCE: &str = "server/probe.rs";
const LINT: &str = "unused_variables";
const CHILD: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/lint_scope/child.inc"
);

#[test]
fn compiler_rejects_module_scope_even_when_it_suppresses_an_out_of_line_child() {
    let source = format!(
        r#"
            #[expect(unused_variables, reason = "compiler fixture")]
            pub mod enclosing {{
                #[path = "{CHILD}"]
                mod child;

                pub fn run() {{
                    let unused_in_parent = 1;
                    child::run();
                }}
            }}
        "#
    );
    assert_eq!(compiler_stream(&source, false).1, 0);
    assert_eq!(compiler_stream(&source, true).1, 2);
    let tree = fixture_tree(&source);
    let findings = crate::rust::findings(&tree);
    assert!(findings.iter().any(|finding| {
        finding.rule == "rust-expect-scope" && finding.subject == "server/probe.rs::enclosing"
    }));
}

#[test]
fn compiler_warning_from_an_unmapped_child_of_a_leaf_fails_closed() {
    let source = format!(
        r#"
            #[expect(unused_variables, reason = "compiler fixture")]
            pub fn run() {{
                #[path = "{CHILD}"]
                mod child;
                let unused_in_parent = 1;
                child::run();
            }}
        "#
    );
    assert_eq!(compiler_stream(&source, false).1, 0);
    let (forced, count) = compiler_stream(&source, true);
    assert_eq!(count, 2);
    let result = findings(
        forced.as_slice(),
        &fixture_tree(&source),
        Path::new(ROOT),
        Input::Collected(&["probe".into()].into()),
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("cannot map source")
    );
}

#[test]
fn compiler_caps_count_distinct_macro_expansions_at_the_outer_call_site() {
    let source = r#"
        macro_rules! inner { () => { let from_macro = 1; }; }
        macro_rules! outer { () => { inner!(); }; }

        #[expect(unused_variables, reason = "compiler fixture")]
        pub fn run() {
            outer!(); outer!();
        }
    "#;
    assert_measurement(source, 2);
}

#[test]
fn compiler_counts_repeated_spans_within_one_invocation() {
    let source = r#"
        macro_rules! inner { () => { let from_macro = 1; }; }
        macro_rules! outer {
            ($($name:ident),+) => { $(let $name = (); let _ = $name; inner!();)+ };
        }

        #[expect(unused_variables, reason = "compiler fixture")]
        pub fn run() {
            outer!(first, second);
        }
    "#;
    assert_eq!(compiler_stream(source, false).1, 0);
    let (forced, count) = compiler_stream(source, true);
    assert_eq!(count, 2);
    let tree = fixture_tree(source);
    let expectations = crate::rust::findings(&tree);
    let measured = file_totals(&forced, &tree);
    assert_eq!(
        crate::registry::assess_fixture(&expectations, &measured, 1),
        [format!(
            "rust-expect:{LINT} {SOURCE}: file total 2 exceeds recorded cap 1"
        )]
    );
}

#[test]
fn compiler_rejects_a_macro_expectation_with_or_without_an_unrelated_cap() {
    let macro_source = r#"
        macro_rules! generated {
            () => {
                #[expect(unused_variables, reason = "hidden in a macro")]
                pub fn run() { let first = 1; let second = 2; }
            };
        }
        generated!();
    "#;
    let unrelated = r#"#[expect(dead_code, reason = "unrelated fixture")]
        fn unrelated() {}"#;
    for trailing in ["", unrelated] {
        let source = format!("{macro_source}\n{trailing}");
        assert_eq!(compiler_stream(&source, false).1, 0);
        let (forced, count) = compiler_stream_with(&source, true, &["--force-warn", "dead_code"]);
        assert_eq!(count, 2);
        let tree = fixture_tree(&source);
        let source_findings = crate::rust::findings(&tree);
        assert!(
            source_findings
                .iter()
                .any(|f| f.rule == "rust-macro-suppression")
        );
        let expectations = source_findings
            .into_iter()
            .filter(|f| f.expect)
            .collect::<Vec<_>>();
        assert_eq!(expectations.len(), usize::from(!trailing.is_empty()));
        let issues =
            crate::registry::assess_fixture(&expectations, &file_totals(&forced, &tree), 1);
        assert_eq!(
            issues,
            [format!(
                "rust-expect:{LINT} {SOURCE}: file total 2 exceeds recorded cap 0"
            )]
        );
    }
}

#[test]
fn compiler_forces_a_metavariable_expectation_on_a_default_lint() {
    let source = r#"
        macro_rules! generated {
            ($attribute:ident) => {
                #[$attribute(non_snake_case, reason = "compiler fixture")]
                pub fn WrongCase() {}
            };
        }
        generated!(expect);
    "#;
    let tree = fixture_tree(source);
    assert!(
        crate::rust::findings(&tree)
            .iter()
            .any(|f| f.rule == "rust-macro-suppression")
    );
    assert_eq!(
        compile(source, "non_snake_case", ["-D", "non_snake_case"]).1,
        0
    );
    let flags = fixture_force_lints(None);
    let (stream, count) = compile(source, "non_snake_case", flags.iter().map(String::as_str));
    assert_eq!(count, 1);
    assert_eq!(
        crate::registry::assess_fixture(&[], &file_totals(&stream, &tree), 0),
        [format!(
            "rust-expect:non_snake_case {SOURCE}: file total 1 exceeds recorded cap 0"
        )]
    );
}

#[test]
fn compiler_forces_another_previously_untracked_default_lint() {
    let source = "pub static bad_name: usize = 1;";
    let flags = fixture_force_lints(None);
    let (stream, count) = compile(
        source,
        "non_upper_case_globals",
        flags.iter().map(String::as_str),
    );
    assert_eq!(count, 1);
    let measured = file_totals(&stream, &fixture_tree(source));
    assert_eq!(
        crate::registry::assess_fixture(&[], &measured, 0),
        [format!(
            "rust-expect:non_upper_case_globals {SOURCE}: file total 1 exceeds recorded cap 0"
        )]
    );
}

#[test]
fn edition_2024_unsafe_operations_exceed_the_lint_cap() {
    let source = r#"
        #[expect(unsafe_op_in_unsafe_fn, reason = "fixture cap")]
        unsafe fn read_twice(pointer: *const u8) -> u8 {
            pointer.read() + pointer.read()
        }

        pub fn entry() {
            let byte = 1;
            std::hint::black_box(unsafe { read_twice(&raw const byte) });
        }
    "#;
    let flags = fixture_force_lints(Some("2024"));
    let (stream, _) = compile(
        source,
        "unsafe_op_in_unsafe_fn",
        ["--edition", "2024"]
            .into_iter()
            .chain(flags.iter().map(String::as_str)),
    );
    let tree = fixture_tree(source);
    let expectations = crate::rust::findings(&tree);
    assert_eq!(
        crate::registry::assess_fixture(&expectations, &file_totals(&stream, &tree), 1),
        [format!(
            "rust-expect:unsafe_op_in_unsafe_fn {SOURCE}: file total 2 exceeds recorded cap 1"
        )]
    );
}

#[test]
fn parallel_lib_and_lib_test_diagnostics_share_the_file_cap() {
    let source = r#"
        #[expect(unused_variables, reason = "at the recorded cap")]
        pub fn run() { let unused = 1; }
    "#;
    let (lib, lib_test) = std::thread::scope(|scope| {
        let lib = scope.spawn(|| compiler_stream(source, true));
        let lib_test = compiler_stream_with(source, true, &["--test"]);
        (lib.join().unwrap(), lib_test)
    });
    assert_eq!((lib.1, lib_test.1), (1, 1));

    let events = [(&lib.0, "lib"), (&lib_test.0, "lib-test")].map(|(stream, invocation)| {
        let mut event: Value =
            serde_json::from_slice(stream.split(|byte| *byte == b'\n').next().unwrap()).unwrap();
        event["message"]["checklist_invocation"] = invocation.into();
        event["target"] = json!({"name": "probe", "src_path": SOURCE, "kind": ["lib"]});
        event
    });
    let tree = fixture_tree(source);
    let expectations = crate::rust::findings(&tree);
    for order in [[0, 1], [1, 0]] {
        let mut interleaved = Vec::new();
        for index in order {
            writeln!(interleaved, "{}", events[index]).unwrap();
        }
        finish_stream(&mut interleaved);
        let measured = unique(
            findings(
                interleaved.as_slice(),
                &tree,
                Path::new(ROOT),
                Input::Collected(&["probe".into()].into()),
            )
            .unwrap(),
            true,
        );
        assert!(crate::registry::assess_fixture(&expectations, &measured, 1).is_empty());
    }
}

#[test]
fn compiler_caps_cover_nested_functions_closures_and_impl_items() {
    let source = r#"
        pub struct Worker;

        impl Worker {
            #[expect(unused_variables, reason = "compiler fixture")]
            pub fn run() {
                let in_method = 1;
                fn nested() {
                    let in_function = 2;
                }
                let closure = || { let in_closure = 3; };
                nested();
                closure();
            }
        }
    "#;
    assert_measurement(source, 3);
}

#[test]
fn compiler_fixture_rejects_nested_expectations_even_when_one_is_inactive() {
    let source = r#"
        #[expect(unused_variables, reason = "compiler fixture")]
        pub fn run() {
            let in_outer = 1;
            #[cfg_attr(any(), expect(unused_variables, reason = "inactive"))]
            fn nested() {
                let in_inner = 2;
            }
            nested();
        }
    "#;
    assert_eq!(compiler_stream(source, false).1, 0);
    assert_eq!(compiler_stream(source, true).1, 2);
    assert_nested_rejected(source);
}

#[test]
fn compiler_fixture_rejects_nested_expectations_under_a_procedural_attribute() {
    let source = r#"
        #[expect(unused_variables, reason = "compiler fixture")]
        pub fn run() {
            let in_outer = 1;
            #[lint_scope::strip_expectation]
            #[expect(unused_variables, reason = "stripped by the attribute")]
            fn nested() {
                let in_inner = 2;
            }
            nested();
        }
    "#;
    let library = build_lint_scope_macro();
    let binding = format!("lint_scope={}", library.display());
    let args = ["--extern", binding.as_str()];
    assert_eq!(compiler_stream_with(source, false, &args).1, 0);
    assert_eq!(compiler_stream_with(source, true, &args).1, 2);
    assert_nested_rejected(source);
}

#[test]
fn compiler_counts_diagnostics_across_sibling_expectations_in_a_file() {
    let source = r#"
        #[expect(unused_variables, reason = "compiler fixture")]
        pub fn first() {
            let first_warning = 1;
            let second_warning = 2;
        }

        #[expect(unused_variables, reason = "compiler fixture")]
        pub fn second() {
            let one_warning = 3;
        }
    "#;
    assert_measurement(source, 3);
}

#[test]
fn compiler_counts_a_sibling_moved_and_stripped_by_a_module_attribute() {
    let source = r#"
        #[lint_scope::nest_sibling]
        pub mod wrapper {
            #[expect(unused_variables, reason = "first cap")]
            pub fn first() {
                let first_warning = 1;
                EXTRA
            }

            #[expect(unused_variables, reason = "second cap")]
            fn second() {
                let second_warning = 2;
            }
        }
    "#;
    let binding = format!("lint_scope={}", build_lint_scope_macro().display());
    let args = ["--extern", binding.as_str()];
    for (extra, count) in [("", 2), ("let extra_warning = 3;", 3)] {
        let source = source.replace("EXTRA", extra);
        assert_eq!(compiler_stream_with(&source, false, &args).1, 0);
        let (forced, forced_count) = compiler_stream_with(&source, true, &args);
        assert_eq!(forced_count, count);
        let tree = fixture_tree(&source);
        let expectations = crate::rust::findings(&tree)
            .into_iter()
            .filter(|finding| finding.expect)
            .collect::<Vec<_>>();
        assert_eq!(expectations.len(), 2);
        let measured = file_totals(&forced, &tree);
        let issues = crate::registry::assess_fixture(&expectations, &measured, 1);
        if count == 2 {
            assert!(issues.is_empty(), "{issues:?}");
        } else {
            assert_eq!(
                issues,
                [format!(
                    "rust-expect:{LINT} {SOURCE}: file total 3 exceeds recorded cap 2"
                )]
            );
        }
    }
}

fn assert_nested_rejected(source: &str) {
    let Err(error) = Source::parse(SOURCE, source) else {
        panic!("nested expectations were accepted");
    };
    assert_eq!(
        error.to_string(),
        "nested expectations for unused_variables: server/probe.rs::run (line 2) and server/probe.rs::run::nested (line 5)"
    );
}

fn build_lint_scope_macro() -> &'static Path {
    static LIBRARY: OnceLock<PathBuf> = OnceLock::new();
    LIBRARY.get_or_init(compile_lint_scope_macro).as_path()
}

fn compile_lint_scope_macro() -> PathBuf {
    let library = std::env::current_exe().unwrap().with_file_name(format!(
        "{}checklist_quality_lint_scope{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    let result = rustc()
        .args(["--crate-type", "proc-macro", "--crate-name", "lint_scope"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/lint_scope/strip_expectation.inc"
        ))
        .arg("-o")
        .arg(&library)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    library
}

fn assert_measurement(source: &str, expected: usize) {
    let tree = fixture_tree(source);
    assert_eq!(compiler_stream(source, false).1, 0);
    let (forced, forced_count) = compiler_stream(source, true);
    assert_eq!(forced_count, expected);
    let measured = file_totals(&forced, &tree);
    assert_eq!(measured.len(), 1);
    assert_eq!(measured[0].subject, SOURCE);
    assert_eq!(measured[0].value, expected);
}

fn file_totals(forced: &[u8], tree: &Tree) -> Vec<crate::Finding> {
    unique(
        findings(
            forced,
            tree,
            Path::new(ROOT),
            Input::Collected(&["probe".into()].into()),
        )
        .unwrap(),
        true,
    )
}

fn fixture_tree(source: &str) -> Tree {
    Tree {
        files: BTreeMap::from([(SOURCE.into(), Source::parse(SOURCE, source).unwrap())]),
    }
}

fn compiler_stream(source: &str, force: bool) -> (Vec<u8>, usize) {
    compiler_stream_with(source, force, &[])
}

fn rustc() -> Command {
    Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
}

fn fixture_force_lints(edition: Option<&str>) -> Vec<String> {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let lints = flags::forced_lints(|| Command::new(&rustc), edition).unwrap();
    flags::force(&lints).map(str::to_owned).collect()
}

fn compiler_stream_with(source: &str, force: bool, extra_args: &[&str]) -> (Vec<u8>, usize) {
    let lint_arg = if force { "--force-warn" } else { "-D" };
    compile(
        source,
        LINT,
        extra_args.iter().copied().chain([lint_arg, LINT]),
    )
}

fn compile<'a>(
    source: &str,
    lint: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> (Vec<u8>, usize) {
    let mut process = rustc()
        .args([
            "--crate-type",
            "lib",
            "--emit=metadata=-",
            "--error-format=json",
        ])
        .args(["-D", "unfulfilled_lint_expectations"])
        .args(args)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    process
        .stdin
        .take()
        .unwrap()
        .write_all(source.as_bytes())
        .unwrap();
    let result = process.wait_with_output().unwrap();
    let diagnostics = String::from_utf8(result.stderr).unwrap();
    assert!(result.status.success(), "{diagnostics}");

    let mut stream = Vec::new();
    let mut count = 0;
    for line in diagnostics.lines() {
        let mut message: Value = serde_json::from_str(&line.replace("<anon>", "probe.rs")).unwrap();
        let code = &message["code"]["code"];
        if !code.is_null() {
            count += usize::from(code == lint);
            message["checklist_invocation"] = "rustc-fixture".into();
            writeln!(
                stream,
                "{}",
                json!({"reason": "compiler-message", "package_id": "probe", "message": message})
            )
            .unwrap();
        }
    }
    finish_stream(&mut stream);
    (stream, count)
}

fn finish_stream(stream: &mut Vec<u8>) {
    writeln!(
        stream,
        "{}",
        json!({"reason": "build-finished", "success": true})
    )
    .unwrap();
}

#[test]
fn clippy_reports_block_depth_four_but_accepts_three() {
    let mut compiler = Command::new("clippy-driver")
        .env(
            "CLIPPY_CONF_DIR",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
        )
        .args([
            "--crate-type=lib",
            "--edition=2024",
            "--emit=metadata=-",
            "--error-format=json",
            "--force-warn=clippy::excessive_nesting",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    compiler.stdin.take().unwrap().write_all(
        b"pub fn fitting(a: bool) { if a { if a {} } }\npub fn deep(a: bool) { if a { if a { if a {} } } }",
    ).unwrap();
    let output = compiler.wait_with_output().unwrap();
    assert!(output.status.success());
    let diagnostics = String::from_utf8(output.stderr).unwrap();
    let nesting: Vec<_> = diagnostics
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["code"]["code"] == "clippy::excessive_nesting")
        .collect();
    assert_eq!(nesting.len(), 1);
    assert_eq!(nesting[0]["spans"][0]["line_start"], 2);
}
