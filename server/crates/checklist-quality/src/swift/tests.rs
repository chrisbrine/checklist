use super::*;

const PATH: &str = "apps/macos/Sources/Example.swift";

fn single_hit(code: &str, rule: &str, name: &str, value: usize, limit: usize, line: usize) {
    assert_eq!(
        findings(PATH, code),
        vec![Finding::new(rule, format!("{PATH}::{name}"), value, limit).at(PATH, line)]
    );
}

fn long_function(statement_count: usize) -> String {
    format!(
        "func run() {{\n{}\n}}",
        "    touch()\n\n".repeat(statement_count)
    )
}

#[test]
fn counts_nonempty_lines_including_signature_and_closing_brace() {
    assert!(findings(PATH, &long_function(48)).is_empty());
    single_hit(&long_function(49), "swift-function-lines", "run", 51, 50, 1);
}

#[test]
fn counts_only_top_level_parameters_in_multiline_signature() {
    let prefix = r"func collect<T>(
    _ values: Dictionary<String, Array<T>>,
    map: @Sendable (T, T) -> (String, Int),
    tuple: (String, String) = (one, two),
    closure: () -> Int = { let pair = [1, 2]; return pair.count },
    result: Any = Lookup<String, Int>()";
    let suffix = ") async throws -> String { return ready }";
    assert!(findings(PATH, &format!("{prefix}{suffix}")).is_empty());
    let code = format!("{prefix},\n    flag: Bool = a < b{suffix}");
    single_hit(&code, "swift-arguments", "collect", 6, 5, 1);
}

#[test]
fn findings_distinguish_type_scopes_and_overloads() {
    let args = "a: Int, b: Int, c: Int, d: Int, e: Int, f: Int, g: Int";
    let code = format!(
        "struct One {{\n    func make(_ count: Int) {{}}\n    func make({args}) {{}}\n}}\n\
         struct Two {{\n    func make() {{}}\n}}"
    );
    single_hit(
        &code,
        "swift-arguments",
        "One.make(a:Int,b:Int,c:Int,d:Int,e:Int,f:Int,g:Int)",
        7,
        5,
        3,
    );
}

#[test]
fn checks_initializers_protocol_requirements_and_operators() {
    let args = "_ a: Int, _ b: Int, _ c: Int, _ d: Int, _ e: Int, _ f: Int, _ g: Int";
    let code = format!(
        "struct Host {{ init?({args}) {{ }} }}\n         func +++<T>({args}) where T: P {{ }}\n         protocol P {{ func load({args}) async throws }}"
    );
    let subjects: Vec<_> = findings(PATH, &code)
        .into_iter()
        .map(|hit| (hit.rule, hit.subject, hit.value))
        .collect();
    assert_eq!(
        subjects,
        ["Host.init", "+++", "P.load"].map(|name| (
            "swift-arguments".to_owned(),
            format!("{PATH}::{name}"),
            7
        ))
    );
}

#[test]
fn measures_nested_blocks_independently_of_indentation() {
    let shallow = "func run() { do { call { do {} } } }";
    let deep = "func run() { do { call { do { do {} } } } }";
    assert!(findings(PATH, shallow).is_empty());
    single_hit(deep, "swift-nesting", "run", 4, 3, 1);
}

#[test]
fn checks_explicit_accessors_and_computed_properties() {
    let nested = "do { do { do { do { do {} } } } }";
    let code = format!(
        "struct Model {{\n  var count: Int {{ @available(*, deprecated) get {{ {nested} }} }}\n}}"
    );
    single_hit(&code, "swift-nesting", "Model.count.get", 5, 3, 2);
    let code = format!("struct Model {{\n  var count: Int {{ {nested} }}\n}}");
    single_hit(&code, "swift-nesting", "Model.count.get", 5, 3, 2);
    let code = format!("struct Model {{\n  var count = 0 {{ didSet {{ {nested} }} }}\n}}");
    single_hit(&code, "swift-nesting", "Model.count.didSet", 5, 3, 2);
}

#[test]
fn checks_subscript_accessors_and_ignores_bodyless_property_requirements() {
    let nested = "do { do { do { do { do {} } } } }";
    let code = format!(
        "protocol P {{ var count: Int {{ get set }} }}\n         struct Model {{ subscript(_ index: Int) -> Int {{ get {{ {nested} }} set {{}} }} }}"
    );
    single_hit(&code, "swift-nesting", "Model.subscript.get", 5, 3, 2);
}

#[test]
fn excludes_nested_local_function_bodies_from_outer_branch_counts() {
    let choices = "a && ".repeat(16);
    let code = format!("func run() {{\n  func nested() {{ let result = {choices}a }}\n}}");
    single_hit(&code, "swift-complexity", "run.nested", 16, 15, 2);
}

#[test]
fn measures_branch_count_at_the_limit_and_above() {
    let mixed = "guard ready else { return }; for item in items { use(item) }; while ready {}\n                 repeat {} while ready; do { try apply() } catch {}\n                 switch value { case .first,\n .second: use(); default: break }\n                 let chosen = a && b || c ? yes : no\n                 #if TEST && DEBUG\n  use(chosen?.value ?? 0)\n #endif";
    let code = format!(
        "func choose() {{\n{}\n{mixed}\n}}",
        "let a = ready && done; ".repeat(5)
    );
    assert!(findings(PATH, &code).is_empty());
    let code = format!(
        "func choose() {{\n{}\n{mixed}\n}}",
        "let a = ready && done; ".repeat(6)
    );
    single_hit(&code, "swift-complexity", "choose", 16, 15, 1);
}

#[test]
fn counts_cyclomatic_paths_at_the_limit_and_above() {
    let cases = (1..=8)
        .map(|n| format!("case {n}: break"))
        .collect::<Vec<_>>()
        .join("\n");
    let switch = format!("switch x {{ case 0: fallthrough\n{cases}\ndefault: break }}");
    let code = format!("func choose() {{ {switch}; if ready {{}} }}");
    assert!(findings(PATH, &code).is_empty());
    let code = format!("func choose() {{ {switch}; if ready {{}}; while ready {{}} }}");
    single_hit(&code, "swift-cyclomatic-complexity", "choose", 11, 10, 1);
}

#[test]
fn counts_cyclomatic_paths_independently_for_nested_callables() {
    let choices = "if ready {} ".repeat(11);
    let code = format!("func run() {{\n func nested() {{ {choices} }}\n}}");
    single_hit(
        &code,
        "swift-cyclomatic-complexity",
        "run.nested",
        11,
        10,
        2,
    );
}

#[test]
fn counts_code_lines_inside_type_bodies() {
    let members = (1..=250)
        .map(|n| format!("let member{n} = 0 // explanation"))
        .collect::<Vec<_>>()
        .join("\n");
    for declaration in [
        "actor Model",
        "class Model",
        "enum Model",
        "extension Model",
        "protocol Model",
        "struct Model",
    ] {
        let check = |extra| {
            let source = format!("{declaration} {{\n{members}\n// comment\n\n{extra}\n}}");
            crate::lexical::scan(&source, crate::lexical::Language::Swift).code
        };
        assert!(findings(PATH, &check("")).is_empty());
        single_hit(
            &check("let extra = 0"),
            "swift-type-body-lines",
            "Model",
            251,
            250,
            1,
        );
    }
}

#[test]
fn counts_only_type_scopes_for_type_depth() {
    let fitting = "extension Outer { func factory() { struct Intermediate {} } }";
    assert!(findings(PATH, fitting).is_empty());
    let deep = "extension Outer { func factory() { struct Intermediate { enum Inner {} } } }";
    single_hit(
        deep,
        "swift-type-nesting",
        "Outer.factory.Intermediate.Inner",
        2,
        1,
        1,
    );
}

#[test]
fn counts_only_function_scopes_for_function_depth() {
    let fitting = "struct Model { func top() { func next() { func last() {} } } }";
    assert!(findings(PATH, fitting).is_empty());
    let deep = "struct Model { func top() { func next() { func last() { func inner() {} } } } }";
    single_hit(
        deep,
        "swift-function-nesting",
        "Model.top.next.last.inner",
        3,
        2,
        1,
    );
}
