use checklist_domain::media_intake::{
    MAX_CAPTURE, MAX_PAGE, MAX_ROWS, MAX_TEXT_BYTES, MAX_TSV_BYTES,
};
use checklist_store::media_intake::{METHODS, Method};
use serde_json::{Map, Value, json};

pub fn worker_tools() -> impl Iterator<Item = (Method, Value)> {
    METHODS
        .iter()
        .copied()
        .filter(|method| method.worker())
        .map(|method| (method, schema(method)))
}

fn schema(method: Method) -> Value {
    use Method::*;
    let identifier = || json!({"type":"string","minLength":1,"maxLength":4000});
    let revision = || json!({"type":"integer","minimum":1,"maximum":9_007_199_254_740_991_i64});
    let uuid = || json!({"type":"string","format":"uuid"});
    let digest = || json!({"type":"string","pattern":"^[0-9a-f]{64}$"});
    let mut fields = Map::new();
    let mut required = Vec::new();
    let mut field = |key: &'static str, shape, mandatory| {
        fields.insert(key.into(), shape);
        if mandatory {
            required.push(key);
        }
    };
    field("project_id", identifier(), true);
    if method != Get {
        field("command_id", uuid(), true);
    }
    if matches!(method, Preview | Publish) {
        field("round_id", identifier(), true);
    } else {
        field("intake_id", identifier(), true);
    }
    if matches!(method, Revise | Confirm | Capture | Publish) {
        field("expected_revision", revision(), true);
    }
    if matches!(method, Preview | Revise) {
        field(
            "mapping",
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
                }}}}}),
            false,
        );
    }
    match method {
        Preview => {
            field(
                "sources",
                json!({"type":"array","minItems":1,"maxItems":MAX_ROWS,"items":{
                "type":"object","additionalProperties":false,"required":["object_id"],"properties":{
                    "object_id":uuid(),"capture_object_id":uuid(),
                    "columns":{"type":"object","maxProperties":64,"additionalProperties":{"type":["string","number","boolean","null"]}}
                }}}),
                false,
            );
            field(
                "text",
                json!({"type":"string","minLength":1,"maxLength":MAX_TEXT_BYTES}),
                false,
            );
            field(
                "tsv",
                json!({"type":"string","minLength":1,"maxLength":MAX_TSV_BYTES}),
                false,
            );
        }
        Get => {
            field(
                "limit",
                json!({"type":"integer","minimum":1,"maximum":MAX_PAGE}),
                false,
            );
            field("cursor", json!({"type":"string","maxLength":1024}), false);
        }
        Revise => field(
            "resolutions",
            json!({"type":"array","maxItems":MAX_ROWS,"items":{
            "type":"object","additionalProperties":false,"required":["row_id","disposition"],"properties":{
                "row_id":identifier(),"disposition":{"enum":["include","skip"]},
                "slot_id":{"type":"string","maxLength":256},"group_id":{"type":"string","maxLength":256},
                "title":{"type":"string","maxLength":2000}
            }}}),
            false,
        ),
        Confirm => {
            field("plan_id", identifier(), true);
            field("plan_digest", digest(), true);
        }
        Capture => {
            field("plan_id", identifier(), true);
            field(
                "row_ids",
                json!({"type":"array","minItems":1,"maxItems":MAX_CAPTURE,"uniqueItems":true,"items":identifier()}),
                true,
            );
        }
        Publish => {
            field(
                "observed_context_token",
                json!({"type":"string","minLength":1,"maxLength":1024}),
                true,
            );
            field(
                "items",
                json!({"type":"array","minItems":1,"items":{
                    "type":"object","additionalProperties":false,
                    "required":["item_id","expected_revision","target_id","review_basis_signature"],
                    "properties":{"item_id":identifier(),"expected_revision":revision(),
                        "target_id":identifier(),"review_basis_signature":digest()}
                }}),
                false,
            );
            field(
                "selection",
                json!({"oneOf":[
                    {"type":"object","additionalProperties":false,"required":["item_count","digest"],
                        "properties":{"item_count":{"type":"integer","minimum":1},"digest":digest(),
                            "window":{"type":"string","maxLength":1024}}},
                    {"type":"object","additionalProperties":false,"required":["staged"],
                        "properties":{"staged":{"type":"string","maxLength":1024}}}
                ]}),
                false,
            );
        }
        PublicationPreview => unreachable!("owner read omitted from MCP"),
    }
    let mut root = json!({"type":"object","properties":fields,"required":required,"additionalProperties":false});
    if method == Preview {
        root["oneOf"] =
            json!([{"required":["text"]},{"required":["tsv"]},{"required":["sources"]}]);
    } else if method == Publish {
        root["oneOf"] = json!([{"required":["items"]},{"required":["selection"]}]);
    }
    root
}
