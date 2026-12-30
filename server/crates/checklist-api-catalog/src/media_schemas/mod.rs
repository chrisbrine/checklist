//! Closed worker MCP JSON schemas for media authoring, intake, and decisions (CL-1016).

pub mod authoring;
pub mod decisions;
pub mod intake;

use serde_json::{Map, Value};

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
        serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": self.props,
            "required": self.required,
        })
    }
}
