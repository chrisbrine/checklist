//! Live `tools/list` schema validation, secret-exclusion checks, and read-only
//! execution verification across every `my_work` section (CL-722).

use super::env::Cl722Env;
use checklist_client::commands::mcp::Mcp;
use checklist_domain::catalog_rules::validate_arguments;
use serde_json::Value;
use std::collections::BTreeMap;

pub(crate) struct ToolCatalog {
    schemas: BTreeMap<String, Value>,
}

impl ToolCatalog {
    pub(crate) fn from_tools_list(tools: &[Value]) -> Self {
        let schemas = tools
            .iter()
            .map(|t| {
                (
                    t["name"].as_str().expect("tool name").to_owned(),
                    t["inputSchema"].clone(),
                )
            })
            .collect();
        Self { schemas }
    }

    pub(crate) fn contains(&self, tool: &str) -> bool {
        self.schemas.contains_key(tool)
    }

    pub(crate) fn validate_call(&self, action: &Value) {
        let tool = action["tool"].as_str().expect("action.tool string");
        let schema = self
            .schemas
            .get(tool)
            .unwrap_or_else(|| panic!("suggested tool {tool:?} not in caller's live tools/list"));
        let args = &action["arguments"];
        validate_arguments(schema, args)
            .unwrap_or_else(|e| panic!("catalog_rules failed for {tool}: {e} args={args}"));
        let validator = jsonschema::validator_for(schema)
            .unwrap_or_else(|e| panic!("invalid jsonschema for {tool}: {e}"));
        assert!(
            validator.is_valid(args),
            "jsonschema rejected {tool} args={args} errors={:?}",
            validator.iter_errors(args).collect::<Vec<_>>()
        );
    }

    pub(crate) fn validate_template(&self, tpl: &Value, missing: &[Value]) {
        let tool = tpl["tool"].as_str().expect("action_template.tool");
        let schema = self
            .schemas
            .get(tool)
            .unwrap_or_else(|| panic!("action_template tool {tool:?} not in caller's tools/list"));
        let props = schema["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("tool {tool} inputSchema missing properties"));
        let args = tpl["arguments"]
            .as_object()
            .unwrap_or_else(|| panic!("action_template.arguments object missing for {tool}"));
        for key in args.keys() {
            assert!(
                key != "claim_token" && props.contains_key(key),
                "action_template {tool} has undeclared or secret arg {key:?} (props={:?})",
                props.keys().collect::<Vec<_>>()
            );
        }
        for entry in missing {
            let field = entry["field"].as_str().expect("missing_inputs.field");
            assert!(
                props.contains_key(field),
                "missing_inputs field {field:?} not declared in {tool} schema (props={:?})",
                props.keys().collect::<Vec<_>>()
            );
        }
        if tpl["callable"] == true {
            self.validate_call(tpl);
        }
    }
}

pub(crate) fn missing_field_names(item: &Value) -> Vec<&str> {
    item["missing_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["field"].as_str())
        .collect()
}

pub(crate) fn missing_source<'a>(item: &'a Value, field: &str) -> Option<&'a str> {
    item["missing_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["field"] == field)
        .and_then(|m| m["source"].as_str())
}

pub(crate) fn assert_no_secrets(val: &Value, secrets: &[&str]) {
    let raw = val.to_string();
    for secret in secrets {
        assert!(!secret.is_empty());
        assert!(!raw.contains(secret), "secret leaked in payload: {val}");
    }
    assert_no_claim_token_key(val);
}

fn assert_no_claim_token_key(val: &Value) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                assert_ne!(k, "claim_token", "claim_token key must never appear: {val}");
                assert_no_claim_token_key(v);
            }
        }
        Value::Array(items) => items.iter().for_each(assert_no_claim_token_key),
        _ => {}
    }
}

pub(crate) fn assert_recommendation_contract(item: &Value, catalog: &ToolCatalog) {
    assert_judgment(item);
    assert_missing_inputs(item);
    assert_read_and_template(item, catalog);
    if !item["next_action"].is_null() {
        assert_safe_next_action(item, &item["next_action"], catalog);
    }
}

fn assert_judgment(item: &Value) {
    let judgment = item["judgment_needed"]
        .as_object()
        .unwrap_or_else(|| panic!("missing judgment_needed on item: {item}"));
    let actor = judgment["owner_or_agent"].as_str().unwrap_or_default();
    let reason_non_empty = !judgment["reason"].as_str().unwrap_or_default().is_empty();
    assert!(
        judgment["required"].is_boolean()
            && matches!(actor, "none" | "agent" | "owner")
            && reason_non_empty,
        "invalid judgment_needed on item: {item}"
    );
}

fn assert_missing_inputs(item: &Value) {
    let missing = item["missing_inputs"]
        .as_array()
        .unwrap_or_else(|| panic!("missing missing_inputs array: {item}"));
    for entry in missing {
        let field_ok = !entry["field"].as_str().unwrap_or_default().is_empty();
        let by = entry["supplied_by"].as_str().unwrap_or_default();
        let by_ok = matches!(
            by,
            "agent" | "caller_session_state" | "owner" | "prior_read"
        );
        let source_ok = !entry["source"].as_str().unwrap_or_default().is_empty();
        assert!(
            field_ok && by_ok && source_ok,
            "invalid missing_input: {entry}"
        );
    }
}

fn assert_read_and_template(item: &Value, catalog: &ToolCatalog) {
    if !item["next_read"].is_null() {
        let nr = &item["next_read"];
        assert_eq!(
            (&nr["kind"], &nr["callable"]),
            (&Value::from("read"), &Value::from(true)),
            "{item}"
        );
        catalog.validate_call(nr);
    }
    if !item["action_template"].is_null() {
        let tpl = &item["action_template"];
        let missing = item["missing_inputs"]
            .as_array()
            .expect("missing_inputs array");
        catalog.validate_template(tpl, missing);
    }
}

fn assert_safe_next_action(item: &Value, next: &Value, catalog: &ToolCatalog) {
    let tool = next["tool"].as_str().expect("next_action.tool");
    assert!(
        catalog.contains(tool),
        "next_action tool {tool} not authorized: {item}"
    );
    assert_eq!(
        next["callable"], true,
        "next_action must be callable: {item}"
    );
    if next["kind"] == "read" {
        catalog.validate_call(next);
    } else {
        assert_ne!(
            tool, "message_send",
            "never emit incomplete message_send: {item}"
        );
        assert_ne!(
            tool, "work_checkpoint",
            "never emit incomplete work_checkpoint: {item}"
        );
        assert_ne!(tool, "message_ack", "opening precedes message_ack: {item}");
    }
}

pub(crate) async fn validate_and_execute_my_work(
    env: &Cl722Env,
    mcp: &mut Mcp,
    catalog: &ToolCatalog,
    view: &Value,
    secrets: &[&str],
) -> usize {
    assert_no_secrets(view, secrets);
    let cmds_before = env.command_count().await;
    let items = collect_my_work_items(view);
    let mut executed = 0usize;
    for item in items {
        assert_recommendation_contract(item, catalog);
        if !item["next_read"].is_null() {
            let tool = item["next_read"]["tool"].as_str().unwrap();
            let args = item["next_read"]["arguments"].clone();
            let reply = env.ok(mcp, tool, args).await;
            assert_no_secrets(&reply, secrets);
            executed += 1;
        }
    }
    assert_eq!(
        env.command_count().await,
        cmds_before,
        "reading my_work and executing next_reads must execute zero commands"
    );
    executed
}

fn collect_my_work_items(view: &Value) -> Vec<&Value> {
    let mut items = vec![&view["recommended_next_step"]];
    for key in [
        "attention",
        "active_claims",
        "active_reviews",
        "coordination",
        "outstanding_replies",
        "planned_assignments",
        "eligible_reviews",
        "waits",
    ] {
        if let Some(arr) = view[key].as_array() {
            items.extend(arr.iter());
        }
    }
    for path in [
        &view["eligible_suggestions"]["items"],
        &view["messages"]["needs_attention"],
        &view["messages"]["ordinary"],
    ] {
        if let Some(arr) = path.as_array() {
            items.extend(arr.iter());
        }
    }
    items
}
