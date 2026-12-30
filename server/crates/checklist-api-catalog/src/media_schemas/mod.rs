//! Closed worker MCP JSON schemas for media authoring, intake, and decisions (CL-1016).

pub mod authoring;
pub mod decisions;
pub mod intake;

use serde_json::{Map, Value, json};

pub(super) fn collect_worker_tools<M: Copy>(
    methods: &'static [M],
    is_worker: fn(M) -> bool,
    build: fn(M) -> Value,
) -> impl Iterator<Item = (M, Value)> {
    methods
        .iter()
        .copied()
        .filter(move |method| is_worker(*method))
        .map(move |method| (method, build(method)))
}

pub(super) fn schema_string(max: usize) -> Value {
    json!({"type":"string","minLength":1,"maxLength":max})
}

pub(super) fn schema_nonblank(max: usize) -> Value {
    json!({"type":"string","minLength":1,"maxLength":max,"pattern":"\\S"})
}

pub(super) fn schema_revision() -> Value {
    json!({"type":"integer","minimum":1,"maximum":9_007_199_254_740_991_i64})
}

pub(super) fn schema_digest() -> Value {
    json!({"type":"string","pattern":"^[0-9a-f]{64}$"})
}

pub(super) fn schema_uuid() -> Value {
    json!({"type":"string","format":"uuid"})
}

pub(super) struct SchemaBuilder {
    pub(super) props: Map<String, Value>,
    pub(super) required: Vec<String>,
}

impl SchemaBuilder {
    pub(super) fn new() -> Self {
        Self {
            props: Map::new(),
            required: Vec::new(),
        }
    }

    pub(super) fn field(&mut self, name: &str, schema: Value, mandatory: bool) {
        self.props.insert(name.into(), schema);
        if mandatory {
            self.required.push(name.to_owned());
        }
    }

    pub(super) fn finish(self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": self.props,
            "required": self.required,
        })
    }
}

macro_rules! schema_fields {
    ($builder:expr, $( $name:expr => ($shape:expr, $req:expr) ),* $(,)?) => {{
        $( $builder.field($name, $shape, $req); )*
    }};
}
pub(super) use schema_fields;
