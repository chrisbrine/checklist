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
    assert!(findings(PATH, &long_function(58)).is_empty());
    single_hit(&long_function(59), "swift-function-lines", "run", 61, 60, 1);
}

#[test]
fn counts_only_top_level_parameters_in_multiline_signature() {
    let prefix = r"func collect<T>(
    _ values: Dictionary<String, Array<T>>,
    map: @Sendable (T, T) -> (String, Int),
    tuple: (String, String) = (one, two),
    closure: () -> Int = { let pair = [1, 2]; return pair.count },
    result: Any = Lookup<String, Int>(),
    flag: Bool = a < b";
    let suffix = ") async throws -> String { return ready }";
    assert!(findings(PATH, &format!("{prefix}{suffix}")).is_empty());
    let code = format!("{prefix},\n    title: String{suffix}");
    single_hit(&code, "swift-arguments", "collect", 7, 6, 1);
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
        6,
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
    let shallow = "func run() { do { call { do { do {} } } } }";
    let deep = "func run() { do { call { do { do { do {} } } } } }";
    assert!(findings(PATH, shallow).is_empty());
    single_hit(deep, "swift-nesting", "run", 5, 4, 1);
}

#[test]
fn checks_explicit_accessors_and_computed_properties() {
    let nested = "do { do { do { do { do {} } } } }";
    let code = format!(
        "struct Model {{\n  var count: Int {{ @available(*, deprecated) get {{ {nested} }} }}\n}}"
    );
    single_hit(&code, "swift-nesting", "Model.count.get", 5, 4, 2);
    let code = format!("struct Model {{\n  var count: Int {{ {nested} }}\n}}");
    single_hit(&code, "swift-nesting", "Model.count.get", 5, 4, 2);
    let code = format!("struct Model {{\n  var count = 0 {{ didSet {{ {nested} }} }}\n}}");
    single_hit(&code, "swift-nesting", "Model.count.didSet", 5, 4, 2);
}

#[test]
fn checks_subscript_accessors_and_ignores_bodyless_property_requirements() {
    let nested = "do { do { do { do { do {} } } } }";
    let code = format!(
        "protocol P {{ var count: Int {{ get set }} }}\n         struct Model {{ subscript(_ index: Int) -> Int {{ get {{ {nested} }} set {{}} }} }}"
    );
    single_hit(&code, "swift-nesting", "Model.subscript.get", 5, 4, 2);
}

#[test]
fn excludes_nested_local_function_bodies_from_outer_branch_counts() {
    let choices = "if yes {} ".repeat(16);
    let code = format!("func run() {{\n  func nested() {{ {choices} }}\n}}");
    single_hit(&code, "swift-complexity", "run.nested", 16, 15, 2);
}

#[test]
fn measures_branch_count_at_the_limit_and_above() {
    let mixed = "guard ready else { return }; for item in items { use(item) }; while ready {}\n                 repeat {} while ready; do { try apply() } catch {}\n                 switch value { case .first,\n .second: use(); default: break }\n                 let chosen = a && b || c ? yes : no\n                 #if TEST && DEBUG\n  use(chosen?.value ?? 0)\n #endif";
    let code = format!(
        "func choose() {{\n{}\n{mixed}\n}}",
        "if ready {} ".repeat(5)
    );
    assert!(findings(PATH, &code).is_empty());
    let code = format!(
        "func choose() {{\n{}\n{mixed}\n}}",
        "if ready {} ".repeat(6)
    );
    single_hit(&code, "swift-complexity", "choose", 16, 15, 1);
}
