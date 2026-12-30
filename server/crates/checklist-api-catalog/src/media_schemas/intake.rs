use super::{
    SchemaBuilder, collect_worker_tools, schema_digest, schema_revision, schema_string, schema_uuid,
};
use checklist_domain::media_intake::{
    MAX_CAPTURE, MAX_PAGE, MAX_ROWS, MAX_TEXT_BYTES, MAX_TSV_BYTES, METHODS, Method,
};
use serde_json::{Value, json};

pub fn worker_tools() -> impl Iterator<Item = (Method, Value)> {
    collect_worker_tools(METHODS, Method::worker, schema)
}

fn schema(method: Method) -> Value {
    use Method::*;
    let mut b = SchemaBuilder::new();
    let id = schema_string(4000);
    b.field("project_id", id.clone(), true);
    if method != Get {
        b.field("command_id", schema_uuid(), true);
    }
    let scope_key = if matches!(method, Preview | Publish) {
        "round_id"
    } else {
        "intake_id"
    };
    b.field(scope_key, id.clone(), true);
    if matches!(method, Revise | Confirm | Capture | Publish) {
        b.field("expected_revision", schema_revision(), true);
    }
    if matches!(method, Preview | Revise) {
        b.field("mapping", mapping_schema(), false);
    }
    method_fields(method, &id, &mut b);
    let mut root = b.finish();
    if method == Preview {
        root["oneOf"] =
            json!([{"required":["text"]},{"required":["tsv"]},{"required":["sources"]}]);
    }
    root
}

fn mapping_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["input"],
    "properties":{"input":{"enum":["selected_files","tsv","explicit_metadata"]},
      "candidate_grouping":{"const":"explicit_preview_only"},
      "assignments":{"type":"array","maxItems":20,"items":{"type":"object",
        "required":["field_id","source"],"additionalProperties":false,"properties":{
          "field_id":{"type":"string","maxLength":256},"source":{"oneOf":[
            {"type":"object","additionalProperties":false,"required":["kind","column_id"],
              "properties":{"kind":{"const":"column"},"column_id":{"type":"string","maxLength":256}}},
            {"type":"object","additionalProperties":false,"required":["kind"],"properties":{"kind":{"enum":["stem","source_index"]}}},
            {"type":"object","additionalProperties":false,"required":["kind","delimiter","index"],
              "properties":{"kind":{"const":"stem_token"},"delimiter":{"type":"string","maxLength":32},"index":{"type":"integer","minimum":0,"maximum":63}}}
          ]}
        }}}}})
}

fn method_fields(method: Method, id: &Value, b: &mut SchemaBuilder) {
    use Method::*;
    let pairs: &[(&str, Value, bool)] = match method {
        Preview => &[
            ("sources", json!({"type":"array","minItems":1,"maxItems":MAX_ROWS,"items":{
                "type":"object","additionalProperties":false,"required":["object_id"],"properties":{
                    "object_id":schema_uuid(),"capture_object_id":schema_uuid(),
                    "columns":{"type":"object","maxProperties":64,"additionalProperties":{"type":["string","number","boolean","null"]}}
                }}}), false),
            ("text", schema_string(MAX_TEXT_BYTES), false),
            ("tsv", schema_string(MAX_TSV_BYTES), false),
        ],
        Get => &[
            ("limit", json!({"type":"integer","minimum":1,"maximum":MAX_PAGE}), false),
            ("cursor", json!({"type":"string","maxLength":1024}), false),
        ],
        Revise => &[(
            "resolutions",
            json!({"type":"array","maxItems":MAX_ROWS,"items":{
                "type":"object","additionalProperties":false,"required":["row_id","disposition"],"properties":{
                    "row_id":id,"disposition":{"enum":["include","skip"]},
                    "slot_id":{"type":"string","maxLength":256},"group_id":{"type":"string","maxLength":256},
                    "title":{"type":"string","maxLength":2000}
                }}}),
            false,
        )],
        Confirm => &[("plan_id", id.clone(), true), ("plan_digest", schema_digest(), true)],
        Capture => &[
            ("plan_id", id.clone(), true),
            ("row_ids", json!({"type":"array","minItems":1,"maxItems":MAX_CAPTURE,"uniqueItems":true,"items":id}), true),
        ],
        Publish => &[
            ("observed_context_token", json!({"type":"string","minLength":1,"maxLength":1024}), true),
            ("items", json!({"type":"array","minItems":1,"items":{
                "type":"object","additionalProperties":false,
                "required":["item_id","expected_revision","target_id","review_basis_signature"],
                "properties":{"item_id":id,"expected_revision":schema_revision(),
                    "target_id":id,"review_basis_signature":schema_digest()}
            }}), true),
        ],
        PublicationPreview => unreachable!("owner read omitted from MCP"),
    };
    for (k, v, req) in pairs {
        b.field(k, v.clone(), *req);
    }
}
