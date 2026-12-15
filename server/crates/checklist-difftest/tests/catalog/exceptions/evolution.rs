//! Contract changes since the final Swift bridge. Validate both endpoints even
//! when a regression would make the changed field disappear from the diff.
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Clone, Copy)]
pub(crate) enum Source {
    Registry,
    Broker,
}

type Catalog = BTreeMap<String, Value>;
type Contracts = BTreeMap<(&'static str, &'static str), &'static str>;

pub(crate) fn rules() -> &'static [Value] {
    static RULES: OnceLock<Vec<Value>> = OnceLock::new();
    RULES.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../fixtures/catalog/contract-deltas.json"
        ))
        .expect("catalog contract fixtures")
    })
}

fn expected(rule: &Value, source: Source) -> Option<&Value> {
    match source {
        Source::Registry => rule.get("rust"),
        Source::Broker => rule.get("broker").or_else(|| rule.get("rust")),
    }
}

fn verify_tool(
    tool: &str,
    rule: &Value,
    source: Source,
    swift: &Catalog,
    rust: &Catalog,
) -> Result<(), &'static str> {
    let path = rule["field"].as_str().unwrap();
    let old = swift.get(tool).ok_or("missing Swift tool")?;
    let new = rust.get(tool).ok_or("missing Rust tool")?;
    if old.pointer(path) != rule.get("swift") {
        return Err("unexpected Swift field");
    }
    if new.pointer(path) != expected(rule, source) {
        return Err("unexpected Rust field");
    }
    if path == "/inputSchema/required" {
        check_required(old, new)?;
    }
    Ok(())
}

fn check_required(old: &Value, new: &Value) -> Result<(), &'static str> {
    let previous = super::required_keys(&old["inputSchema"]["required"]).ok_or("Swift keys")?;
    let keys = super::required_keys(&new["inputSchema"]["required"]).ok_or("Rust keys")?;
    if previous.contains("command_id") && !super::broker_admitted(Some(new)) {
        return Err("command ID removed without broker admission");
    }
    for key in keys {
        let property = &new["inputSchema"]["properties"][key];
        if !property.is_object() || property["deprecated"] == true {
            return Err("required field missing or deprecated");
        }
    }
    Ok(())
}

pub(crate) fn verify(source: Source, scope: &str, swift: &Catalog, rust: &Catalog) -> Contracts {
    let mut verified = Contracts::new();
    if !super::connected(scope) {
        return verified;
    }
    for rule in rules() {
        verify_rule(&mut verified, rule, source, scope, swift, rust);
    }
    verified
}

fn verify_rule(
    verified: &mut Contracts,
    rule: &'static Value,
    source: Source,
    scope: &str,
    swift: &Catalog,
    rust: &Catalog,
) {
    let present = rule["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s == scope);
    let field = rule["field"].as_str().unwrap();
    let contract = rule["contract"].as_str().unwrap();
    for name in rule["tools"].as_array().unwrap() {
        let name = name.as_str().unwrap();
        assert_eq!(
            rust.contains_key(name),
            present,
            "{scope}/{name} availability"
        );
        if !present {
            continue;
        }
        verify_tool(name, rule, source, swift, rust)
            .unwrap_or_else(|why| panic!("{scope}/{name}{field}: {why} ({contract})"));
        assert!(
            verified.insert((name, field), contract).is_none(),
            "duplicate {name}{field}"
        );
    }
}

#[test]
fn audited_changes_are_exact_and_distinguish_missing_from_null() {
    use serde_json::json;
    let rule = rules()
        .iter()
        .find(|rule| rule["field"] == "/inputSchema/properties/checks/items")
        .unwrap();
    let old = Catalog::from([(
        "review_record".into(),
        json!({"inputSchema":{"properties":{"checks":{}}}}),
    )]);
    let mut new = old.clone();
    let check = |swift: &Catalog, rust: &Catalog| {
        verify_tool("review_record", rule, Source::Registry, swift, rust)
    };
    assert!(check(&old, &new).is_err());
    new.get_mut("review_record").unwrap()["inputSchema"]["properties"]["checks"]["items"] =
        rule["rust"].clone();
    assert_eq!(check(&old, &new), Ok(()));
    let mut null = old.clone();
    null.get_mut("review_record").unwrap()["inputSchema"]["properties"]["checks"]["items"] =
        Value::Null;
    assert!(check(&null, &new).is_err());
    new.get_mut("review_record").unwrap()["inputSchema"]["properties"]["checks"]["items"]["required"] =
        json!([]);
    assert!(check(&old, &new).is_err());
}
