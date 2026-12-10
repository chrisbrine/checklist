use super::{analyze, symbols::audit};

pub(super) fn issues(inputs: &[(&str, &str, bool)]) -> Vec<(String, String)> {
    let parsed: Vec<_> = inputs
        .iter()
        .map(|(path, source, test)| (*path, analyze(path, source).expect("valid fixture"), *test))
        .collect();
    audit(parsed.iter().map(|(path, file, test)| (*path, file, *test)))
        .into_iter()
        .map(|finding| (finding.rule, finding.subject))
        .collect()
}

#[test]
fn a_second_declaration_comments_strings_and_local_use_do_not_prove_cross_file_use() {
    let findings = issues(&[
        (
            "a.rs",
            "pub fn orphan() {} fn same_file() { orphan(); }",
            false,
        ),
        (
            "b.rs",
            r#"fn orphan() {} /* orphan(); */ const TEXT: &str = "orphan";"#,
            false,
        ),
    ]);
    assert_eq!(
        findings,
        [("rust-unused-public".to_owned(), "a.rs::orphan".to_owned())]
    );
}

#[test]
fn cross_file_calls_reexports_method_calls_and_macro_uses_count() {
    let findings = issues(&[
        (
            "a.rs",
            "pub struct Container; impl Container { pub fn r#type(&self) {} } pub fn draw() {}",
            false,
        ),
        (
            "b.rs",
            "pub use crate::a::Container as Alias; fn draw_scene(x: Alias) { x.r#type(); scene!(draw); }",
            false,
        ),
        ("c.rs", "fn scene(value: crate::b::Alias) {}", false),
    ]);
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn finds_production_items_used_only_by_test_code() {
    let findings = issues(&[
        (
            "a.rs",
            r#"
                struct Fixture;
                fn helper() { helper(); }
                fn shared() {}
                fn caller() { shared(); }
                #[cfg(test)]
                fn test_use() { helper(); shared(); }
                #[cfg(test)]
                fn test_setup() {}
            "#,
            false,
        ),
        (
            "test_support.rs",
            "fn run(_: super::Fixture) { super::test_setup(); }",
            true,
        ),
    ]);
    assert_eq!(
        findings,
        [
            (
                "rust-production-test-only".to_owned(),
                "a.rs::Fixture".to_owned()
            ),
            (
                "rust-production-test-only".to_owned(),
                "a.rs::helper".to_owned()
            ),
        ]
    );
}

#[test]
fn test_ranges_require_test_in_each_enabled_cfg_branch() {
    let file = analyze(
        "a.rs",
        concat!(
            "fn production() {}\n",
            "#[cfg(any(all(test, unix), test))]\n",
            "#[doc = \"comment\"]\n",
            "mod helpers {\n",
            "    fn helper() {}\n",
            "}\n",
            "#[cfg(any(test, unix))]\n",
            "fn maybe_production() {}\n",
            "#[tokio::test]\n",
            "async fn runs_in_tests() {}\n",
        ),
    )
    .expect("valid fixture");
    assert_eq!(file.test_lines, [2..=6, 9..=10]);
}

#[test]
fn only_exact_fixture_predicates_can_exclude_items_from_production() {
    let file = analyze(
        "lib.rs",
        r#"
        #[cfg(feature = "difftest-fixture")]
        fn diff() {}
        #[cfg(all(feature = "media-intake-test-support", unix))]
        fn media() {}
        #[cfg(any(feature = "difftest-fixture", all(feature = "media-intake-test-support", unix)))]
        fn either() {}
        #[cfg(not(not(feature = "difftest-fixture")))]
        fn double_negative() {}
        #[cfg(not(feature = "difftest-fixture"))]
        fn release() {}
        #[cfg(any(feature = "difftest-fixture", unix))]
        fn maybe_release() {}
        #[cfg(feature = "difftest-fixture-extra")]
        fn unrelated_feature() {}
        #[cfg(difftest_fixture)]
        fn unrelated_flag() {}
        #[cfg(custom = "media-intake-test-support")]
        fn unrelated_key() {}
        "#,
    )
    .expect("valid fixture");
    let fixture_items: Vec<_> = file
        .declarations
        .iter()
        .filter(|item| item.test_only)
        .map(|item| item.name.as_str())
        .collect();
    assert_eq!(
        fixture_items,
        ["diff", "media", "either", "double_negative"]
    );
}

#[test]
fn fixture_module_scope_excludes_nested_child_files_from_production() {
    use crate::tree::{Source, Tree};

    let files = [
        (
            "src/lib.rs",
            r#"
            fn fixture_helper() {}
            #[cfg(feature = "difftest-fixture")]
            mod outer { mod support; }
            "#,
        ),
        ("src/outer/support.rs", "mod leaf;"),
        (
            "src/outer/support/leaf.rs",
            "fn run() { crate::fixture_helper(); }",
        ),
    ];
    let tree = Tree {
        files: files
            .into_iter()
            .map(|(path, code)| (path.into(), Source::parse(path, code).unwrap()))
            .collect(),
    };
    let production = tree.reachable("src/lib.rs", false);
    let tests = tree.reachable("src/lib.rs", true);
    assert_eq!(production.len(), 1);
    assert_eq!(tests.len(), files.len());
    let findings = audit(tests.iter().map(|path| {
        let rust = tree.files[path].rust.as_ref().unwrap();
        (path.as_str(), rust, !production.contains(path))
    }));
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].rule, "rust-production-test-only");
    assert_eq!(findings[0].subject, "src/lib.rs::fixture_helper");
}

#[test]
fn mixed_module_links_carry_inline_ancestry_and_test_context() {
    let file = analyze(
        "lib.rs",
        r#"
        #[cfg(test)]
        mod outer {
            #[path = "alternate.rs"]
            mod fixtures;
            include!("helpers.rs");
        }
        mod production;
    "#,
    )
    .expect("valid fixture");
    let fetched: Vec<_> = file
        .modules
        .iter()
        .map(|module| {
            (
                module.name.as_str(),
                module
                    .directory
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                module.explicit.as_deref(),
                module.include,
                module.test_only,
            )
        })
        .collect();
    assert_eq!(
        fetched,
        [
            ("fixtures", vec!["outer"], Some("alternate.rs"), false, true),
            ("helpers", vec!["outer"], Some("helpers.rs"), true, true),
            ("production", vec![], None, false, false),
        ]
    );
}

#[test]
fn block_nesting_resolves_from_one_based_source_columns() {
    let file = analyze(
        "lib.rs",
        concat!(
            "struct Server;\n",
            "impl Server {\n",
            "    fn run(&self) {\n",
            "        if true {\n",
            "            loop { break; }\n",
            "        }\n",
            "    }\n",
            "}\n",
            "impl Runner for Server { fn run(&self) {} }\n",
        ),
    )
    .expect("valid fixture");
    assert_eq!(file.nesting_at(5, 20), 4);
    assert_eq!(file.nesting_at(4, 17), 4);
    assert_eq!(file.nesting_at(1, 1), 0);
}

#[test]
fn lint_names_survive_cfg_attr_and_missing_reasons_fail_separately() {
    let findings = issues(&[(
        "lib.rs",
        r#"
                #![allow(unused)]
                #[cfg_attr(test, allow(dead_code, unused_variables))]
                #[expect(clippy::too_many_lines, reason = "fits here")]
                fn declared() {}
                #[expect(dead_code, reason = "  ")]
                fn missing_reason() {}
            "#,
        false,
    )]);
    assert_eq!(
        findings,
        [
            ("rust-allow".to_owned(), "lib.rs#unused".to_owned()),
            (
                "rust-allow".to_owned(),
                "lib.rs::declared#dead_code".to_owned()
            ),
            (
                "rust-allow".to_owned(),
                "lib.rs::declared#unused_variables".to_owned()
            ),
            (
                "rust-expect:clippy::too_many_lines".to_owned(),
                "lib.rs::declared".to_owned()
            ),
            (
                "rust-expect:dead_code".to_owned(),
                "lib.rs::missing_reason".to_owned()
            ),
            (
                "rust-expect-reason".to_owned(),
                "lib.rs::missing_reason".to_owned()
            ),
        ]
    );
}

#[test]
fn ordinary_attributes_and_lint_text_do_not_generate_findings() {
    let findings = issues(&[(
        "lib.rs",
        r##"
            #[deny(unused)]
            #[doc = "#[allow(unused)]"]
            fn no_suppressions() {}
        "##,
        false,
    )]);
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn inferred_types_of_used_public_apis_count_as_used() {
    let findings = issues(&[
        (
            "a.rs",
            "pub struct Input; pub struct Outcome; pub struct Job { pub input: Input } \
             pub fn process(_: Job) -> Outcome { Outcome }",
            false,
        ),
        (
            "b.rs",
            "fn run(job: Job) { let _ = &job.input; process(job); }",
            false,
        ),
    ]);
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn serde_default_path_counts_as_a_production_call() {
    let findings = issues(&[(
        "a.rs",
        r#"fn one() -> i32 { 1 }
           struct Lane { #[serde(default = "one")] units: i32 }
           #[test] fn checks_default() { assert_eq!(one(), 1); }"#,
        false,
    )]);
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn serde_derived_fields_count_as_production_uses() {
    for derive in ["serde::Serialize", "Deserialize"] {
        let source = format!(
            "#[derive({derive})] pub struct Wire {{ pub payload: u32 }} fn send(_: Wire) {{}}"
        );
        let findings = issues(&[
            ("wire.rs", &source, false),
            (
                "tests.rs",
                "fn check(wire: Wire) { let _ = wire.payload; }",
                true,
            ),
        ]);
        assert!(findings.is_empty(), "{derive}: {findings:?}");
    }
}

#[test]
fn serde_derives_leave_other_symbol_findings_intact() {
    let findings = issues(&[
        (
            "wire.rs",
            r#"#[derive(Serialize)]
               pub struct Wire { pub payload: u32, pub unread: u32 }
               impl Wire { pub fn check_value(&self) {} }
               pub struct Plain { pub payload: u32 }
               fn send(_: Wire, _: Plain) {}"#,
            false,
        ),
        (
            "tests.rs",
            "fn check(wire: Wire, plain: Plain) { wire.check_value(); let _ = (wire.payload, plain.payload); }",
            true,
        ),
    ]);
    let expected = [
        ("rust-unused-public", "wire.rs::Wire::unread"),
        ("rust-production-test-only", "wire.rs::Wire::check_value"),
        ("rust-production-test-only", "wire.rs::Plain::payload"),
    ]
    .map(|(rule, subject)| (rule.to_owned(), subject.to_owned()));
    assert_eq!(findings, expected);
}

#[test]
fn only_leaf_item_attributes_can_own_expectations() {
    let file = super::analyze(
        "lib.rs",
        r#"
            #![expect(dead_code, reason = "crate")]
            #[expect(dead_code, reason = "module")]
            mod outer {
                #[expect(dead_code, reason = "struct")]
                struct Owner(#[expect(dead_code, reason = "field")] u8);
                #[expect(dead_code, reason = "impl")]
                impl Owner {
                    #[expect(dead_code, reason = "method")]
                    fn good() {
                        #[expect(dead_code, reason = "statement")]
                        let value = 0;
                    }
                }
                #[expect(dead_code, reason = "trait")]
                trait Contract {}
            }
        "#,
    )
    .unwrap();
    let invalid = file
        .suppressions
        .iter()
        .filter(|finding| finding.rule == "rust-expect-scope")
        .count();
    assert_eq!(invalid, 6);
    assert_eq!(file.expectations.len(), 2);
}
#[test]
fn macro_tokens_reject_lint_attributes_even_with_metavariables_or_cfg() {
    let source = r##"
        macro_rules! define {
            ($lint:ident) => { #[expect($lint)] fn generated() {} };
        }
        forward!(#[cfg_attr(unix, cfg_attr(test, r#allow(unused))) ] fn item() {});
        forward!(#![allow(dead_code)]);
        forward!("#[expect(dead_code)]", #[doc = "#[allow(unused)]"]);
    "##;
    let parsed = super::analyze("server/example.rs", source).unwrap();
    let locations: Vec<_> = parsed
        .suppressions
        .iter()
        .map(|f| f.location.as_deref().unwrap())
        .collect();
    assert_eq!(
        locations,
        [
            "server/example.rs:3",
            "server/example.rs:5",
            "server/example.rs:6"
        ]
    );
    assert!(
        parsed
            .suppressions
            .iter()
            .all(|f| f.rule == "rust-macro-suppression")
    );
    assert!(parsed.expectations.is_empty());
}
