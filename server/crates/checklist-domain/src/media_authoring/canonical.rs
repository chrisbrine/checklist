use super::{atom, bit, number, sha256};
use ring::digest::{Context, SHA256};
use serde_json::Value;
use std::fmt::Write as _;

const MEDIA_CANONICAL_V1: &str = "checklist.media.canonical.v1";

pub fn signature(value: &Value) -> String {
    sha256(&canonical(value))
}

pub fn canonical(value: &Value) -> Vec<u8> {
    let mut output = Vec::new();
    atom(&mut output, MEDIA_CANONICAL_V1);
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
            match value.as_f64().filter(|n| n.is_finite()) {
                Some(finite) => atom(out, &number(finite)),
                None => atom(out, &value.to_string()),
            }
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

/// The canonical v1 manifest basis, with the ordered items encoded one at a time.
pub struct ManifestDigest {
    hash: Context,
    tail: Vec<u8>,
}

impl ManifestDigest {
    pub fn new(round: &str, definition: &str, context: &str, count: u64) -> Self {
        let mut prefix = Vec::new();
        for value in [MEDIA_CANONICAL_V1, "object", "4", "context_id"] {
            atom(&mut prefix, value);
        }
        encode(&mut prefix, &Value::String(context.to_owned()));
        for value in ["items", "array", &count.to_string()] {
            atom(&mut prefix, value);
        }
        let mut hash = Context::new(&SHA256);
        hash.update(&prefix);
        let mut tail = Vec::new();
        atom(&mut tail, "round_id");
        encode(&mut tail, &Value::String(round.to_owned()));
        atom(&mut tail, "type_revision_id");
        encode(&mut tail, &Value::String(definition.to_owned()));
        Self { hash, tail }
    }

    pub fn push(&mut self, member: &Value) {
        let mut bytes = Vec::new();
        encode(&mut bytes, member);
        self.hash.update(&bytes);
    }

    pub fn finish(mut self) -> String {
        self.hash.update(&self.tail);
        let mut hex = String::with_capacity(64);
        for byte in self.hash.finish().as_ref() {
            write!(&mut hex, "{byte:02x}").expect("write to string");
        }
        hex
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
