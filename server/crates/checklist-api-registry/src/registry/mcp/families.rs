use super::{
    AgentAction, OnceLock, Permission, Value, json,
    schema::{input_schema, wire_definition},
};

mod communication;
#[cfg(test)]
mod evidence_refs_tests;
mod host;
mod projects;
mod storage;
mod work;

pub(super) struct Tool {
    pub(super) name: &'static str,
    pub(super) read_only: bool,
    pub(super) schema: Value,
    pub(super) actions: Vec<AgentAction>,
    description: &'static str,
}

impl Tool {
    fn read(name: &'static str, fields: &[&str], required: &[&str]) -> Self {
        Self::new(name, true, input_schema(fields, required))
    }

    fn write(name: &'static str, fields: &[&str], required: &[&str]) -> Self {
        Self::new(name, false, input_schema(fields, required))
    }

    fn workflow(name: &'static str, fields: &[&str]) -> Self {
        let mut fields = fields.to_vec();
        fields.extend(["command_id", "project_id"]);
        Self::write(name, &fields, &["command_id", "project_id"])
    }

    fn command(name: &'static str, required: &[&str], optional: &[&str]) -> Self {
        let mut required = required.to_vec();
        required.extend(["command_id", "project_id"]);
        let mut fields = required.clone();
        fields.extend(optional);
        Self::write(name, &fields, &required)
    }

    fn new(name: &'static str, read_only: bool, schema: Value) -> Self {
        let permission = if read_only {
            Permission::Read
        } else {
            Permission::Write
        };
        Self {
            name,
            read_only,
            schema,
            actions: vec![worker_action(name, permission)],
            description: name,
        }
    }

    fn roles(mut self, roles: &[&'static str]) -> Self {
        let action = self.actions[0];
        self.actions = roles
            .iter()
            .map(|&role| AgentAction { role, ..action })
            .collect();
        self
    }

    fn with_actions(mut self, actions: impl IntoIterator<Item = AgentAction>) -> Self {
        self.actions = actions.into_iter().collect();
        self
    }

    fn described(mut self, description: &'static str) -> Self {
        self.description = description;
        self
    }

    fn property(mut self, name: &str, schema: Value) -> Self {
        self.schema["properties"][name] = schema;
        self
    }

    fn admit_wire_fields(&mut self) {
        let Some(definition) = wire_definition(self.name) else {
            return;
        };
        let wire = definition["inputSchema"]["properties"]
            .as_object()
            .expect("catalog wire properties");
        let admitted = self.schema["properties"]
            .as_object_mut()
            .expect("catalog argument properties");
        for (name, property) in wire {
            admitted
                .entry(name.clone())
                .or_insert_with(|| property.clone());
        }
    }

    pub(super) fn definition(&self) -> Value {
        let mut definition = self.source_definition();
        checklist_domain::catalog_rules::lift_top_level_combinators(self.name, &mut definition);
        definition
    }

    fn source_definition(&self) -> Value {
        let mut definition = wire_definition(self.name).cloned().unwrap_or_else(|| {
            json!({
                "name": self.name,
                "description": self.description,
                "inputSchema": self.schema,
                "annotations": {"readOnlyHint": self.read_only, "openWorldHint": false},
            })
        });
        checklist_domain::catalog_rules::publish_input_contract(
            self.name,
            self.read_only,
            &mut definition,
        );
        if self.read_only {
            return definition;
        }
        let schema = &mut definition["inputSchema"];
        checklist_domain::catalog_rules::publish_file_scopes(self.name, schema);
        let Some(command_id) = schema["properties"].get_mut("command_id") else {
            return definition;
        };
        command_id.as_object_mut().unwrap().remove("description");
        let required = schema["required"].as_array_mut().unwrap();
        if !required.iter().any(|key| key == "command_id") {
            required.push(json!("command_id"));
        }
        definition
    }
}

pub(super) fn worker_read(method: &'static str) -> AgentAction {
    worker_action(method, Permission::Read)
}

fn worker_action(method: &'static str, permission: Permission) -> AgentAction {
    AgentAction {
        method,
        capability: method,
        role: "worker",
        permission,
    }
}

fn read_roles<const N: usize>(action: AgentAction, roles: [&'static str; N]) -> [AgentAction; N] {
    roles.map(|role| AgentAction { role, ..action })
}

pub(super) fn tools() -> &'static [Tool] {
    static TOOLS: OnceLock<Vec<Tool>> = OnceLock::new();
    TOOLS.get_or_init(|| {
        let mut tools = Vec::new();
        work::extend(&mut tools);
        projects::extend(&mut tools);
        communication::extend(&mut tools);
        storage::extend(&mut tools);
        host::extend(&mut tools);
        for tool in &mut tools {
            tool.admit_wire_fields();
        }
        tools.sort_unstable_by_key(|tool| tool.name);
        tools
    })
}

pub(super) fn find_tool(name: &str) -> Option<&'static Tool> {
    let tools = tools();
    tools
        .binary_search_by_key(&name, |tool| tool.name)
        .ok()
        .map(|index| &tools[index])
}

pub(in crate::registry) fn registered_command_actions(name: &str) -> Option<Vec<AgentAction>> {
    find_tool(name)
        .filter(|tool| !tool.read_only)
        .map(|tool| tool.actions.clone())
}

#[cfg(test)]
mod lifted_tests {
    use super::tools;
    use checklist_domain::catalog_rules::{LIFTED_RULES, TOP_LEVEL_COMBINATORS};
    use serde_json::Value;
    use std::collections::BTreeSet;

    fn has_top_level_combinator(schema: &Value) -> bool {
        TOP_LEVEL_COMBINATORS
            .iter()
            .any(|key| schema.get(key).is_some())
    }

    fn rule(name: &str) -> &'static str {
        let found = LIFTED_RULES.iter().find(|(tool, _)| *tool == name);
        found
            .unwrap_or_else(|| panic!("{name} has no lifted rule sentence"))
            .1
    }

    /// Checks one tool and returns whether its source schema had a combinator.
    fn check(name: &str, source: &Value, published: &Value) -> bool {
        let (from, to) = (&source["inputSchema"], &published["inputSchema"]);
        assert!(
            !has_top_level_combinator(to),
            "{name} publishes a top-level combinator"
        );
        for key in ["type", "properties", "required", "additionalProperties"] {
            assert_eq!(to.get(key), from.get(key), "{name} changed {key}");
        }
        if !has_top_level_combinator(from) {
            assert_eq!(published, source, "{name} changed without a combinator");
            return false;
        }
        let expected = format!("{} {}", source["description"].as_str().unwrap(), rule(name));
        assert_eq!(published["description"], expected.as_str(), "{name}");
        true
    }

    #[test]
    fn published_release_set_schema_accepts_cursor_map_without_revisions() {
        let tool = super::find_tool("release_set_complete").unwrap().definition();
        let schema = &tool["inputSchema"];
        let required = schema["required"].as_array().unwrap();
        assert!(required.contains(&"release_set".into()));
        assert!(!required.contains(&"expected_task_revisions".into()));
        assert_eq!(schema["properties"]["direction_cursors"]["additionalProperties"]["type"], "string");
    }

    #[test]
    fn published_review_report_body_matches_the_server_byte_limit() {
        let tool = super::find_tool("review_evidence_add").unwrap().definition();
        let body = &tool["inputSchema"]["properties"]["body"];
        assert_eq!(body["maxLength"], 64_000);
        assert!(body["description"].as_str().unwrap().contains("64,000 UTF-8 bytes"));
        assert!(tool["description"].as_str().unwrap().contains("64,000 UTF-8 bytes"));
    }

    #[test]
    fn published_verdict_schemas_include_blocked_rows_and_decision_digests() {
        for method in ["review_record", "review_draft_save"] {
            let tool = super::find_tool(method).unwrap().definition();
            let schema = &tool["inputSchema"];
            assert_assessment_contract(schema);
            assert!(schema["properties"].get("reason").is_some());
            assert!(!schema["required"].as_array().unwrap().contains(&"reason".into()));
        }
    }

    fn assert_assessment_contract(schema: &Value) {
        let assessment = &schema["properties"]["review_assessment"]["properties"];
        for field in ["acceptance", "project_requirements", "additional_requirements"] {
            let row = &assessment[field]["items"]["properties"];
            assert!(row["result"]["enum"].as_array().unwrap().contains(&"blocked".into()));
            assert_eq!(row["rationale"]["maxLength"], 8_000);
            assert!(
                row["rationale"]["description"]
                    .as_str()
                    .unwrap()
                    .contains("8,000 UTF-8 bytes")
            );
            let refs = row["evidence_refs"]["items"]["oneOf"].as_array().unwrap();
            assert!(refs.iter().any(|r| r["properties"].get("decision_sha256").is_some()));
        }
    }

    #[test]
    fn published_catalog_has_no_top_level_combinator() {
        let combined: BTreeSet<_> = tools()
            .iter()
            .filter(|tool| check(tool.name, &tool.source_definition(), &tool.definition()))
            .map(|tool| tool.name)
            .collect();
        let rules: BTreeSet<_> = LIFTED_RULES.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            rules, combined,
            "lifted rule table must match the combined tools"
        );
        assert_eq!(rules.len(), LIFTED_RULES.len(), "duplicate lifted rule");
    }
}
