#[path = "exceptions/discovery.rs"]
pub(super) mod discovery;
#[path = "exceptions/evolution.rs"]
pub(super) mod evolution;
#[path = "exceptions/work_wire.rs"]
mod work_wire;
use super::{CatalogDifference, broker_wire::WIRE as BROKER};
use checklist_domain::catalog_rules::{LIFTED_RULES, TOP_LEVEL_COMBINATORS};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const ADMISSION: &str = "docs/server/api.md:175–181, 194–216";
const EVIDENCE_MANIFEST: &str = "docs/mcp-contract.md:417";
pub(super) const BROKER_COMMAND_ID: &str =
    "Omit for a new command; reuse the original ID only to retry identical input.";
const LEGACY_COMMAND_ID: &str = "A new random UUID for each distinct command. Reuse the same UUID only to retry the same command with the same input.";
const LEGACY_MEDIA_COMMAND_ID: &str = "Use a new random UUID for a distinct command; retry the identical input with its original UUID.";

pub(super) fn reason(
    scope: &str,
    difference: &CatalogDifference<'_>,
    definition: Option<&Value>,
) -> Option<&'static str> {
    let (tool, field, swift, rust) = difference;
    if field.is_empty() {
        return work_wire::catalog_membership(scope, tool, *swift, *rust);
    }
    if connected(scope)
        && field == "/annotations/readOnlyHint"
        && *swift == Some(&Value::Bool(true))
        && *rust == Some(&Value::Bool(false))
        && broker_admitted(definition)
        && let Some(contract) = admitted_preview(tool)
    {
        return Some(contract);
    }
    if field == "/inputSchema/required"
        && let Some(contract) = required_difference(*swift, *rust, broker_admitted(definition))
    {
        return Some(contract);
    }
    if field == "/inputSchema/properties/command_id/description"
        && (swift.is_none()
            || connected(scope)
                && matches!(
                    swift.and_then(Value::as_str),
                    Some(LEGACY_COMMAND_ID | LEGACY_MEDIA_COMMAND_ID)
                ))
        && rust.and_then(Value::as_str) == Some(BROKER_COMMAND_ID)
        && broker_admitted(definition)
    {
        return Some(ADMISSION);
    }
    let discovery = discovery::reason(connected(scope), tool, field, (*swift, *rust), definition);
    if let Some(contract) = lifted(&(*tool, field.clone(), *swift, *rust)).or(discovery) {
        return Some(contract);
    }
    BROKER
        .iter()
        .chain(work_wire::WIRE)
        .find_map(|rule| {
            (rule
                .scope
                .map_or_else(|| connected(scope), |expected| expected == scope)
                && rule.tool == *tool
                && rule.field == field
                && field_matches(rule.swift, *swift)
                && field_matches(rule.rust, *rust))
            .then_some(rule.contract)
        })
        .or_else(|| wire_reason(scope, difference))
}

#[test]
fn catalog_exceptions_match_broker_command_id_text() {
    let definition = json!({
        "annotations":{"readOnlyHint":false},
        "inputSchema":{"properties":{"command_id":{"format":"uuid"}},"required":["project_id"]}
    });
    let old = json!(LEGACY_COMMAND_ID);
    let media = json!(LEGACY_MEDIA_COMMAND_ID);
    let new = json!(BROKER_COMMAND_ID);
    let drift = json!("Use any ID.");
    for (previous, expected) in [
        (None, Some(ADMISSION)),
        (Some(&old), Some(ADMISSION)),
        (Some(&media), Some(ADMISSION)),
        (Some(&drift), None),
    ] {
        let difference = (
            "message_send",
            "/inputSchema/properties/command_id/description".into(),
            previous,
            Some(&new),
        );
        assert_eq!(reason("enrolled", &difference, Some(&definition)), expected);
    }
}

fn wire_rules() -> &'static [Value] {
    static RULES: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    RULES.get_or_init(|| {
        let mut rules: Vec<Value> =
            serde_json::from_str(include_str!("../../fixtures/catalog/legacy-wire.json")).unwrap();
        rules
            .extend(serde_json::from_str::<Vec<Value>>(include_str!("storage_wire.json")).unwrap());
        rules.extend(serde_json::from_str::<Vec<Value>>(include_str!("pass31_wire.json")).unwrap());
        rules
    })
}

fn wire_reason(
    scope: &str,
    (name, path, swift, rust): &CatalogDifference<'_>,
) -> Option<&'static str> {
    wire_rules().iter().find(|row| {
        row.get("scope")
            .map_or_else(|| connected(scope), |explicit| explicit == scope)
            && row["tool"] == *name
            && row["field"] == *path
            && row.get("swift") == *swift
            && row.get("rust") == *rust
    })?["contract"]
        .as_str()
}

fn field_matches(encoded: &str, actual: Option<&Value>) -> bool {
    let expected = (!encoded.trim().is_empty())
        .then(|| serde_json::from_str(encoded).expect("valid exception JSON"));
    actual == expected.as_ref()
}

fn connected(scope: &str) -> bool {
    matches!(scope, "enrolled" | "reviewer" | "combined")
}

fn admitted_preview(tool: &str) -> Option<&'static str> {
    match tool {
        "attachment_cleanup_preview" => Some("docs/server/api.md:194–207, 676"),
        "attachment_read" => Some("docs/server/api.md:194–207, 682"),
        "backup_incomplete_preview" => Some("docs/server/api.md:194–207, 687"),
        "import_preview" => Some("docs/server/api.md:194–207, 705"),
        _ => None,
    }
}

fn reviewer_omission(tool: &str) -> Option<&'static str> {
    static OMITTED: std::sync::OnceLock<std::collections::BTreeMap<String, Vec<String>>> =
        std::sync::OnceLock::new();
    OMITTED
        .get_or_init(|| {
            serde_json::from_str(include_str!(
                "../../fixtures/catalog/reviewer-omissions.json"
            ))
            .unwrap()
        })
        .iter()
        .find_map(|(contract, names)| {
            names
                .iter()
                .any(|name| name == tool)
                .then_some(contract.as_str())
        })
}

fn broker_admitted(definition: Option<&Value>) -> bool {
    definition.is_some_and(|tool| {
        tool["annotations"]["readOnlyHint"] == false
            && tool["inputSchema"]["properties"]["command_id"]["format"] == "uuid"
            && tool["inputSchema"]["required"]
                .as_array()
                .is_some_and(|fields| !fields.iter().any(|field| field == "command_id"))
    })
}

fn required_difference(
    swift: Option<&Value>,
    rust: Option<&Value>,
    admitted: bool,
) -> Option<&'static str> {
    let mut old = required_keys(swift?)?;
    let new = required_keys(rust?)?;
    if old == new {
        Some("docs/server/difftest.md:97–105")
    } else if admitted && old.remove("command_id") && old == new {
        Some(ADMISSION)
    } else {
        None
    }
}

fn required_keys(array: &Value) -> Option<BTreeSet<&str>> {
    let values = array.as_array()?;
    let keys: BTreeSet<_> = values.iter().map(Value::as_str).collect::<Option<_>>()?;
    (keys.len() == values.len()).then_some(keys)
}

fn lifted((tool, field, swift, rust): &CatalogDifference<'_>) -> Option<&'static str> {
    let (_, rule) = LIFTED_RULES.iter().find(|(name, _)| name == tool)?;
    let key = field.strip_prefix("/inputSchema/").unwrap_or_default();
    let removed = rust.is_none() && swift.is_some() && TOP_LEVEL_COMBINATORS.contains(&key);
    let text = |value: &Option<&Value>| value.and_then(Value::as_str).map(str::to_owned);
    let added = text(swift).map(|old| format!("{old} {rule}"));
    (removed || field == "/description" && text(rust) == added && added.is_some())
        .then_some("docs/server/api.md:1635–1656")
}

// docs/mcp-contract.md:169–175, 346–351, 435–436.
const REVIEWER_WRITES: &[&str] = &[
    "batch_review_record",
    "review_draft_save",
    "review_evidence_add",
    "review_record",
];

pub(super) struct WireException {
    scope: Option<&'static str>,
    tool: &'static str,
    field: &'static str,
    swift: &'static str,
    rust: &'static str,
    contract: &'static str,
}

impl WireException {
    pub(super) const fn new(
        scope: Option<&'static str>,
        tool: &'static str,
        field: &'static str,
        swift: &'static str,
        rust: &'static str,
        contract: &'static str,
    ) -> Self {
        Self {
            scope,
            tool,
            field,
            swift,
            rust,
            contract,
        }
    }
}

#[test]
fn catalog_exceptions_do_not_hide_missing_shared_tools() {
    for name in [
        "message_send",
        "task_context",
        "attachment_read",
        "history_list",
    ] {
        let legacy = json!({"name":name});
        let difference = (name, String::new(), Some(&legacy), None);
        for scope in ["enrolled", "reviewer", "combined"] {
            assert_eq!(reason(scope, &difference, None), None, "{scope}/{name}");
        }
    }
}

#[test]
fn catalog_exceptions_apply_only_to_the_approved_role_and_shape() {
    let legacy = json!({"name":"review_record"});
    let omission = ("review_record", String::new(), Some(&legacy), None);
    assert!(reason("enrolled", &omission, None).is_some());
    for scope in ["reviewer", "combined", "setup", "disconnected"] {
        assert_eq!(reason(scope, &omission, None), None, "{scope}");
    }
    for name in ["agent_message_send", "agent_resolve"] {
        let diff = (name, String::new(), Some(&legacy), None);
        for scope in ["enrolled", "reviewer", "combined"] {
            assert!(reason(scope, &diff, None).is_some(), "{scope}/{name}");
        }
        for scope in ["setup", "disconnected"] {
            assert_eq!(reason(scope, &diff, None), None, "{scope}/{name}");
        }
    }
    let bounded = json!({"type":"number","minimum":0,"maximum":45});
    let unbounded = json!({"type":"number","minimum":0});
    let wait = |value| {
        (
            "operation_wait",
            "/inputSchema/properties/timeout_seconds".into(),
            None,
            Some(value),
        )
    };
    assert!(reason("reviewer", &wait(&bounded), None).is_some());
    assert_eq!(reason("reviewer", &wait(&unbounded), None), None);
    assert_eq!(reason("setup", &wait(&bounded), None), None);
}

#[test]
fn catalog_exceptions_limit_service_info_help_to_its_exact_scope_and_text() {
    for (scope, other) in [("disconnected", "setup"), ("setup", "disconnected")] {
        let rule = wire_rules()
            .iter()
            .find(|rule| rule["scope"] == scope && rule["tool"] == "service_info")
            .expect("limited discovery comparison");
        let swift = rule["swift"].clone();
        let rust = rule["rust"].clone();
        let drift = json!("unrelated help");
        let difference = |value| {
            (
                "service_info",
                "/description".into(),
                Some(&swift),
                Some(value),
            )
        };
        assert!(reason(scope, &difference(&rust), None).is_some());
        assert_eq!(reason(scope, &difference(&drift), None), None);
        for other in [other, "enrolled", "reviewer", "combined"] {
            assert_eq!(reason(other, &difference(&rust), None), None, "{other}");
        }
    }
}

#[test]
fn catalog_exceptions_preserve_scope_and_required_keys_for_admitted_writes() {
    let read = json!({"annotations":{"readOnlyHint":true}});
    let write = json!({"annotations":{"readOnlyHint":false},"inputSchema":{
        "properties":{"command_id":{"format":"uuid"}},"required":["project_id","body"]}});
    let previous = json!(["command_id", "project_id", "body"]);
    let admitted = json!(["project_id", "body"]);
    let missing_scope = json!(["body"]);
    let required = |fields| {
        (
            "message_send",
            "/inputSchema/required".into(),
            Some(&previous),
            Some(fields),
        )
    };
    assert!(reason("reviewer", &required(&admitted), Some(&write)).is_some());
    assert_eq!(reason("reviewer", &required(&admitted), Some(&read)), None);
    assert_eq!(
        reason("reviewer", &required(&missing_scope), Some(&write)),
        None
    );
}
