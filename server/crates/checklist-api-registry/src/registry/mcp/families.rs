use super::{
    AgentAction, OnceLock, Permission, Value, json,
    schema::{input_schema, wire_definition},
};

mod communication;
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
        let Some(wire) = wire_definition(self.name) else {
            return json!({
                "name": self.name,
                "description": self.description,
                "inputSchema": self.schema,
                "annotations": {"readOnlyHint": self.read_only, "openWorldHint": false},
            });
        };
        let mut definition = wire.clone();
        if self.read_only {
            return definition;
        }
        let schema = &mut definition["inputSchema"];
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
