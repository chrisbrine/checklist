use checklist_domain::media_authoring::{atom, bit, number, sha256};
use serde_json::Value;

pub fn signature(value: &Value) -> String {
    sha256(&canonical(value))
}

pub fn canonical(value: &Value) -> Vec<u8> {
    let mut output = Vec::new();
    atom(&mut output, "checklist.media.canonical.v1");
    encode(&mut output, value);
    output
}

fn encode(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => atom(out, "null"),
        Value::Bool(value) => {
            atom(out, "bool");
            atom(out, bit(*value));
        }
        Value::String(value) => {
            atom(out, "text");
            atom(out, value);
        }
        Value::Number(value) => {
            atom(out, "number");
            atom(out, &number(value.as_f64().expect("finite JSON number")));
        }
        Value::Array(values) => {
            atom(out, "array");
            atom(out, &values.len().to_string());
            for value in values {
                encode(out, value);
            }
        }
        Value::Object(values) => {
            atom(out, "object");
            atom(out, &values.len().to_string());
            let mut keys: Vec<_> = values.keys().collect();
            keys.sort_unstable();
            for key in keys {
                atom(out, key);
                encode(out, &values[key]);
            }
        }
    }
}

pub fn manifest_basis(
    round: &str,
    definition: &str,
    context: &str,
    mut members: Vec<Value>,
) -> Value {
    members.sort_by(|a, b| a["item_id"].as_str().cmp(&b["item_id"].as_str()));
    serde_json::json!({"round_id":round,"type_revision_id":definition,"context_id":context,"items":members})
}
