use super::exceptions::known_refusal;
use super::samples::{add_optional, alternatives, example, variant_sample};
use super::*;

pub(super) async fn probe(mcp: &Mcp<'_>) {
    let mut refusals = Vec::new();
    for (name, tool) in &mcp.catalog {
        check_tool(mcp, name, tool, &mut refusals).await;
    }
    assert!(
        refusals.is_empty(),
        "Published arguments refused:\n{}",
        refusals.join("\n")
    );
}

pub(super) async fn check_tool(
    mcp: &Mcp<'_>,
    name: &str,
    tool: &Value,
    refusals: &mut Vec<String>,
) {
    let schema = &tool["inputSchema"];
    let mut minimum = required_arguments(name, schema);
    add_sample_fields(name, schema, &mut minimum, alternatives(name));
    let base = call(mcp, name, tool, minimum.clone()).await;
    check_required(mcp, name, tool, (&minimum, &base), refusals).await;
    let guard = validation_guard(mcp, name, tool, &minimum).await;
    record_result(name, "<minimum>", &base, guard.is_some(), refusals);
    for (field, property) in schema["properties"].as_object().unwrap() {
        if minimum.get(field).is_some()
            || (field == "command_id" && tool["annotations"]["readOnlyHint"] == false)
        {
            continue;
        }
        let mut args = minimum.clone();
        add_optional(name, field, property, &mut args);
        let reply = call(mcp, name, tool, args.clone()).await;
        let key = guard.as_deref().filter(|key| args.get(key).is_some());
        let validated = needs_control(&reply)
            && optional_control(mcp, name, tool, args, key.unwrap_or(field)).await;
        record_result(name, field, &reply, validated, refusals);
    }
    check_variants(mcp, name, tool, &minimum, refusals).await;
}

/// Send each published `kind` variant of an object field, so an advertised
/// variant that the handler refuses needs a recorded exception.
async fn check_variants(
    mcp: &Mcp<'_>,
    name: &str,
    tool: &Value,
    minimum: &Value,
    refusals: &mut Vec<String>,
) {
    for (field, property) in tool["inputSchema"]["properties"].as_object().unwrap() {
        let variants = property["oneOf"].as_array().into_iter().flatten();
        for (kind, variant) in variants.filter_map(|variant| {
            let kind = variant["properties"]["kind"]["const"].as_str()?;
            Some((kind, variant))
        }) {
            let mut args = minimum.clone();
            if name == "message_send" && field == "expected_reply_from" {
                args["expects_reply"] = json!(true);
                if kind == "session" {
                    args["recipient"] = json!({"kind": "session", "session_id": "core-a-reviewer"});
                }
            }
            args[field] = variant_sample(name, &format!("{field}.{kind}"))
                .unwrap_or_else(|| required_arguments(name, variant));
            let reply = call(mcp, name, tool, args).await;
            record_result(name, &format!("{field}.{kind}"), &reply, false, refusals);
        }
    }
}

/// Omitting any one published required field from the schema-minimal call
/// must make the handler refuse that input. A refusal from an earlier record
/// lookup shows nothing about the field, so it fails here. The minimal call
/// without a field is also what a schema without that field would send, so
/// dropping a required field from a published schema fails the probe too.
async fn check_required(
    mcp: &Mcp<'_>,
    name: &str,
    tool: &Value,
    (minimum, base): (&Value, &Value),
    refusals: &mut Vec<String>,
) {
    if known_refusal(name, "<minimum>").is_some() {
        return;
    }
    for field in tool["inputSchema"]["required"].as_array().unwrap() {
        let field = field.as_str().unwrap();
        if matches!(field, "project_id" | "command_id") {
            continue;
        }
        let reply = omitted(mcp, name, tool, minimum.clone(), field).await;
        let rule = field_rule(field).filter(|rule| base["error"]["code"] != *rule);
        if omission_refused(&reply, field, rule) {
            continue;
        }
        refusals.push(format!(
            "{name}.{field}: the handler does not refuse a call without this required field"
        ));
    }
}

/// A field of `args` whose wrong-typed value the handler refuses as input.
/// When an optional field's call stops at a later refusal, the probe repeats
/// it with this field malformed to show the handler still checks its input.
async fn validation_guard(mcp: &Mcp<'_>, name: &str, tool: &Value, args: &Value) -> Option<String> {
    for field in args.as_object().unwrap().keys() {
        if field == "project_id" || (field == "command_id" && name != "command_status") {
            continue;
        }
        if optional_control(mcp, name, tool, args.clone(), field).await {
            return Some(field.clone());
        }
    }
    None
}

/// The reply to `args` without `field`. A private backup command answers with
/// its worker's argument parser, which this fixture does not run.
async fn omitted(mcp: &Mcp<'_>, name: &str, tool: &Value, mut args: Value, field: &str) -> Value {
    args.as_object_mut().unwrap().remove(field);
    if let Some(method) = private_backup(name) {
        return match backup_arguments(name, method, &args) {
            Ok(()) => json!({}),
            Err(_) => json!({"error":{"code":"INVALID_INPUT","details":{}}}),
        };
    }
    finished(mcp, name, tool, args).await
}

/// An input refusal for the omitted `field`, or its own refusal `rule` when
/// the call with the field present did not get that refusal.
fn omission_refused(reply: &Value, field: &str, rule: Option<&str>) -> bool {
    let error = &reply["error"];
    let named = error["details"]["field"]
        .as_str()
        .is_none_or(|named| named == field);
    named && (input_refused(reply) || rule.is_some_and(|rule| error["code"] == rule))
}

/// Refusals a handler gives for one missing field instead of `INVALID_INPUT`:
/// a claim is authenticated by its token, and a project can require an Epic on
/// every ticket. A schema-minimal call never passes with one of these.
const FIELD_RULES: &[(&str, &str)] = &[("claim_token", "STALE_CLAIM"), ("epic_id", "EPIC_REQUIRED")];

fn field_rule(field: &str) -> Option<&'static str> {
    FIELD_RULES
        .iter()
        .find_map(|(name, rule)| (*name == field).then_some(*rule))
}

async fn optional_control(
    mcp: &Mcp<'_>,
    name: &str,
    tool: &Value,
    mut args: Value,
    field: &str,
) -> bool {
    args[field] = if args[field].is_object() {
        json!(false)
    } else {
        json!({})
    };
    rejects_input(mcp, name, tool, args).await
}

async fn rejects_input(mcp: &Mcp<'_>, name: &str, tool: &Value, args: Value) -> bool {
    input_refused(&finished(mcp, name, tool, args).await)
}

/// The final reply, or the admission of a private backup command whose work
/// runs outside this fixture.
async fn finished(mcp: &Mcp<'_>, name: &str, tool: &Value, args: Value) -> Value {
    let admission = request(mcp, name, tool, args).await;
    if private_backup(name).is_some() {
        return admission;
    }
    mcp.operations.finish(mcp, &admission).await
}

fn input_refused(reply: &Value) -> bool {
    matches!(
        reply["error"]["code"].as_str(),
        Some("INVALID_INPUT" | "REVISION_REQUIRED")
    ) && reply["error"]["details"]["expected"] != "declared parameter of this tool"
}

fn record_result(
    name: &str,
    field: &str,
    reply: &Value,
    validated: bool,
    refusals: &mut Vec<String>,
) {
    if let Some(stale) = stale_exception(name, field, reply) {
        refusals.push(stale);
    } else if missing_field_refusal(field, reply) || !shows_validation(name, field, reply, validated) {
        let outcome = &reply["command_outcome"];
        let error = &reply["error"];
        refusals.push(format!(
            "{name}.{field}: no handler validation demonstrated ({outcome}, {error})"
        ));
    }
}

/// A recorded refusal whose call the handler now accepts.
fn stale_exception(name: &str, field: &str, reply: &Value) -> Option<String> {
    if !reply["error"].is_null() || !completed(name, reply) {
        return None;
    }
    let reason = known_refusal(name, field)?;
    Some(format!(
        "{name}.{field}: the handler accepts this input now; remove its exception ({reason})"
    ))
}

fn shows_validation(name: &str, field: &str, reply: &Value, validated: bool) -> bool {
    let minimum = field == "<minimum>";
    match reply["error"]["code"].as_str() {
        None => completed(name, reply),
        Some("INVALID_INPUT" | "REVISION_REQUIRED") => known_refusal(name, field).is_some(),
        Some("CURSOR_RESET") => matches!(
            field,
            "cursor"
                | "after"
                | "direction_cursor"
                | "history_cursor"
                | "since_cursor"
                | "notification_ref"
        ),
        Some("NOT_FOUND") if !minimum => reply["error"]["details"]["field"] == field || validated,
        Some("FORBIDDEN") => validated && forbidden_expected(name, field),
        Some(_) => validated && needs_control(reply),
    }
}

/// A schema-minimal call refused as if one of its fields were missing.
fn missing_field_refusal(field: &str, reply: &Value) -> bool {
    field == "<minimum>" && FIELD_RULES.iter().any(|rule| reply["error"]["code"] == rule.1)
}

fn forbidden_expected(name: &str, field: &str) -> bool {
    matches!(
        (name, field),
        ("message_ack", _) | ("history_list", "conversation_id") | ("session_update", "state")
    )
}

fn needs_control(reply: &Value) -> bool {
    matches!(
        reply["error"]["code"].as_str(),
        Some(
            "BACKUP_RETENTION_ANSWER_REFUSED"
                | "BLOCKING_REQUEST_EXISTS"
                | "BULK_CONFLICT"
                | "DUPLICATE_WAIT"
                | "EPIC_HAS_TICKETS"
                | "EVIDENCE_STALE"
                | "FORBIDDEN"
                | "IMPORT_SOURCE_UNAVAILABLE"
                | "INVALID_CONTENT"
                | "INVALID_TRANSITION"
                | "KEY_CONFLICT"
                | "MANAGED_FILE_NOT_SETTLEABLE"
                | "MANAGED_ORIGINAL_NOT_SETTLEABLE"
                | "NOT_FOUND"
                | "ORCHESTRATOR_DESIGNATION_ANSWER_REFUSED"
                | "POLICY_CHANGED"
                | "RECIPIENT_CHANGED"
                | "RECOVERY_REQUIRED"
                | "REVIEW_INDEPENDENCE"
                | "REVIEW_TARGET_MISMATCH"
                | "REVISION_CONFLICT"
                | "STALE_CLAIM"
                | "TARGET_CHANGED"
                | "TRIAGE_ORCHESTRATOR_CONFLICT"
                | "UNDO_UNAVAILABLE"
        )
    )
}

fn completed(name: &str, reply: &Value) -> bool {
    reply.is_object()
        && match reply["command_outcome"].as_str() {
            None | Some("succeeded") => true,
            Some("accepted") => private_backup(name).is_some() && reply["operation_id"].is_string(),
            _ => false,
        }
}

async fn call(mcp: &Mcp<'_>, name: &str, tool: &Value, args: Value) -> Value {
    if let Some(method) = private_backup(name) {
        backup_arguments(name, method, &args).unwrap();
    }
    finished(mcp, name, tool, args).await
}

async fn request(mcp: &Mcp<'_>, name: &str, tool: &Value, mut args: Value) -> Value {
    super::live::refresh(mcp, name, &mut args).await;
    if tool["annotations"]["readOnlyHint"] == true {
        mcp.fixture.call(mcp.worker, name, args, JSON, "").await
    } else {
        mcp.fixture
            .admitted_call(mcp.worker, name, args, (JSON, ""))
            .await
            .0
    }
}

fn private_backup(name: &str) -> Option<checklist_domain::backup_records::Method> {
    use checklist_domain::backup_records::Method;
    match name {
        "backup_create" => Some(Method::Create),
        "backup_incomplete_preview" => Some(Method::IncompletePreview),
        "backup_incomplete_retire" => Some(Method::IncompleteRetire),
        _ => None,
    }
}

fn backup_arguments(
    name: &str,
    method: checklist_domain::backup_records::Method,
    args: &Value,
) -> Result<(), checklist_store_core::Error> {
    // Snapshot and object maintenance run outside this registry fixture. Check
    // the private worker's actual argument parser before treating admission as evidence.
    let params = serde_json::to_string(&json!({"arguments": args})).unwrap();
    let ignore_revision = checklist_domain::catalog_rules::ignored_revision(name, false);
    let args = checklist_api_registry_core::Input::from_mcp_value(
        name,
        args.clone(),
        &params,
        None,
        ignore_revision,
    )?
    .args;
    checklist_store_runtime::backup_records::validate(method, &args)
}

fn required_arguments(name: &str, schema: &Value) -> Value {
    let fields: Map<_, _> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|required| {
            let key = required.as_str().unwrap();
            (
                key.to_owned(),
                example(name, key, &schema["properties"][key]),
            )
        })
        .collect();
    Value::Object(fields)
}

fn add_sample_fields(name: &str, schema: &Value, args: &mut Value, samples: &[(&str, &str)]) {
    let fields = args.as_object_mut().unwrap();
    for &(key, value) in samples {
        assert!(schema["properties"].get(key).is_some(), "{name}.{key}");
        fields.entry(key.to_owned()).or_insert_with(|| {
            if value.is_empty() {
                example(name, key, &schema["properties"][key])
            } else {
                json!(value)
            }
        });
    }
}
