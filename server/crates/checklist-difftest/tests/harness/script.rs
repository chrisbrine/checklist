use checklist_difftest::invocation::valid_name;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) struct Fixture {
    pub roles: BTreeMap<String, String>,
    pub steps: Vec<Step>,
    identities: BTreeMap<String, String>,
}

pub(super) struct Step {
    pub id: String,
    pub caller: String,
    pub method: String,
    pub parameters: Value,
    expect: Value,
    bindings: BTreeMap<String, String>,
}

fn validate_fixture_identities(
    roles: &BTreeMap<String, String>,
    identities: &BTreeMap<String, String>,
) -> Result<(), String> {
    let recognized = [
        "owner",
        "worker",
        "independent_reviewer",
        "orchestrator",
        "verified_child",
        "revoked_worker",
        "foreign_worker",
        "machine_fixture",
    ];
    let identity_types = [
        "project",
        "session",
        "subject",
        "generation",
        "link",
        "operation",
        "command",
        "event",
        "time",
    ];
    if roles.is_empty()
        || roles
            .values()
            .any(|role| !recognized.contains(&role.as_str()))
        || identities
            .values()
            .any(|kind| !identity_types.contains(&kind.as_str()))
    {
        return Err("invalid fixture role or identity type".into());
    }
    Ok(())
}

impl Fixture {
    pub(super) fn parse(raw: &str) -> Result<Self, String> {
        let root: Value = serde_json::from_str(raw).map_err(|_| "invalid fixture JSON")?;
        require_keys(&root, &["version", "roles", "steps", "identities"])?;
        if root["version"] != 1 {
            return Err("unrecognized fixture version".into());
        }
        let roles = string_map(&root["roles"])?;
        let identities = string_map(&root["identities"])?;
        validate_fixture_identities(&roles, &identities)?;
        let steps = root["steps"]
            .as_array()
            .filter(|steps| (1..=1000).contains(&steps.len()))
            .ok_or("expected bounded ordered steps")?;
        let mut seen = BTreeSet::new();
        let mut result = Vec::with_capacity(steps.len());
        for step in steps {
            if step.get("barrier").is_some() {
                return Err("no barrier implementation registered for this suite".into());
            }
            require_keys(
                step,
                &["id", "caller", "method", "parameters", "expect", "bindings"],
            )?;
            let id = name(&step["id"])?;
            if !seen.insert(id.clone()) {
                return Err("duplicate fixture step".into());
            }
            let caller = name(&step["caller"])?;
            if !roles.contains_key(&caller) {
                return Err("undeclared step caller".into());
            }
            let bindings = step
                .get("bindings")
                .map(string_map)
                .transpose()?
                .unwrap_or_default();
            if bindings
                .iter()
                .any(|(key, path)| !identities.contains_key(key) || !path.starts_with('/'))
            {
                return Err("invalid output reference binding".into());
            }
            if !step["parameters"].is_object() || !step["expect"].is_object() {
                return Err("expected parameter and assertion objects".into());
            }
            result.push(Step {
                id,
                caller,
                method: name(&step["method"])?,
                parameters: step["parameters"].clone(),
                expect: step["expect"].clone(),
                bindings,
            });
        }
        Ok(Self {
            roles,
            identities,
            steps: result,
        })
    }

    pub(super) fn bindings(&self) -> Bindings<'_> {
        Bindings {
            types: &self.identities,
            values: BTreeMap::new(),
        }
    }
}

pub(super) struct Bindings<'a> {
    types: &'a BTreeMap<String, String>,
    values: BTreeMap<String, Value>,
}

impl Bindings<'_> {
    pub(super) fn bind(&mut self, name: &str, value: &Value) -> Result<(), String> {
        let kind = self.types.get(name).ok_or("undeclared identity")?;
        if !identity_value(kind, value) {
            return Err(format!("wrong value type for identity {name}"));
        }
        if let Some(existing) = self.values.get(name) {
            return if existing == value {
                Ok(())
            } else {
                Err(format!("identity changed: {name}"))
            };
        }
        let reused = self.values.iter().any(|(existing_name, existing)| {
            self.types[existing_name] == *kind && same_identity(existing, value)
        });
        if kind != "time" && reused {
            return Err(format!("identity is already bound: {name}"));
        }
        self.values.insert(name.into(), value.clone());
        Ok(())
    }

    pub(super) fn expand(&self, value: &Value) -> Result<Value, String> {
        match value {
            Value::Array(items) => items.iter().map(|item| self.expand(item)).collect(),
            Value::Object(fields) if fields.len() == 1 && fields.contains_key("$ref") => {
                let name = fields["$ref"].as_str().ok_or("invalid fixture reference")?;
                self.values
                    .get(name)
                    .cloned()
                    .ok_or("fixture refers to an unbound identity".into())
            }
            Value::Object(fields) => fields
                .iter()
                .map(|(key, child)| Ok((key.clone(), self.expand(child)?)))
                .collect(),
            _ => Ok(value.clone()),
        }
    }

    pub(super) fn normalize(
        &mut self,
        step: &Step,
        reply: &Value,
        backend: &str,
    ) -> Result<Value, String> {
        for (name, path) in &step.bindings {
            let value = reply.pointer(path).ok_or_else(|| {
                format!(
                    "{} {backend} missing binding {path}, actual code {}",
                    step.id,
                    outcome_code(reply)
                )
            })?;
            self.bind(name, value)
                .map_err(|error| format!("{} {backend} {path}: {error}", step.id))?;
        }
        let mut normalized = reply.clone();
        self.normalize_value(&step.expect, &mut normalized, "")
            .map_err(|path| step.mismatch(backend, &path, reply))?;
        Ok(normalized)
    }

    fn normalize_value(
        &self,
        expected: &Value,
        value: &mut Value,
        path: &str,
    ) -> Result<(), String> {
        let path_error = || {
            if path.is_empty() {
                "/".into()
            } else {
                path.into()
            }
        };
        if let Some(reference) = expected
            .as_object()
            .filter(|fields| fields.len() == 1)
            .and_then(|fields| fields.get("$ref"))
        {
            let raw = reference.as_str().and_then(|name| self.values.get(name));
            if raw != Some(&*value) {
                return Err(path_error());
            }
            *value = expected.clone();
            return Ok(());
        }

        match value {
            Value::Object(fields) => {
                if fields.contains_key("$ref") {
                    return Err(path_error());
                }
                for (key, child) in fields {
                    self.normalize_value(&expected[key.as_str()], child, &field_path(path, key))?;
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter_mut().enumerate() {
                    self.normalize_value(&expected[index], child, &format!("{path}/{index}"))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn receipt(&self, step: &Step) -> BTreeMap<String, Value> {
        step.bindings
            .keys()
            .map(|name| (name.clone(), self.values[name].clone()))
            .collect()
    }
}

impl Step {
    pub(super) fn check(&self, normalized: &Value, backend: &str) -> Result<(), String> {
        match difference(&self.expect, normalized) {
            Some(path) => Err(self.mismatch(backend, &path, normalized)),
            None => Ok(()),
        }
    }

    fn mismatch(&self, backend: &str, path: &str, actual: &Value) -> String {
        format!(
            "{} {backend} first differing field {path}, expected code {}, actual code {}",
            self.id,
            outcome_code(&self.expect),
            outcome_code(actual)
        )
    }
}

pub(super) fn outcome_code(value: &Value) -> &str {
    value["code"]
        .as_str()
        .filter(|code| valid_name(code))
        .unwrap_or("success")
}

fn identity_value(kind: &str, value: &Value) -> bool {
    match kind {
        "time" => value.as_i64().is_some(),
        "event" | "operation" | "command" => value
            .as_str()
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
        _ => value.as_str().is_some_and(valid_name),
    }
}

fn same_identity(left: &Value, right: &Value) -> bool {
    let parse = |value: &Value| value.as_str().and_then(|id| uuid::Uuid::parse_str(id).ok());
    match (parse(left), parse(right)) {
        (Some(left), Some(right)) => left == right,
        _ => left == right,
    }
}

pub(super) fn difference(expected: &Value, actual: &Value) -> Option<String> {
    walk_difference(expected, actual, "")
}

fn walk_difference(expected: &Value, actual: &Value, path: &str) -> Option<String> {
    let at = || {
        if path.is_empty() {
            "/".into()
        } else {
            path.into()
        }
    };
    match (expected, actual) {
        (Value::Object(left), Value::Object(right)) => {
            for (key, value) in left {
                let path = field_path(path, key);
                let Some(other) = right.get(key) else {
                    return Some(path);
                };
                if let Some(first) = walk_difference(value, other, &path) {
                    return Some(first);
                }
            }
            (left.len() != right.len()).then(at)
        }
        (Value::Array(left), Value::Array(right)) => {
            for (index, (item, other)) in left.iter().zip(right).enumerate() {
                if let Some(first) = walk_difference(item, other, &format!("{path}/{index}")) {
                    return Some(first);
                }
            }
            (left.len() != right.len()).then(at)
        }
        _ => (expected != actual).then(at),
    }
}

fn field_path(parent: &str, key: &str) -> String {
    format!("{parent}/{}", key.replace('~', "~0").replace('/', "~1"))
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    hex_digest(ring::digest::digest(&ring::digest::SHA256, bytes))
}

pub(super) fn file_digest(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0u8; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            return Ok(hex_digest(hash.finish()));
        }
        hash.update(&buffer[..count]);
    }
}

fn hex_digest(digest: ring::digest::Digest) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(super) fn epoch_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("wall clock")
        .as_secs() as i64
}

pub(super) fn check_event_times(
    reply: &Value,
    [start, finish]: [i64; 2],
    last: &mut i64,
) -> Result<(), &'static str> {
    for event in reply["events"].as_array().into_iter().flatten() {
        let time = event["occurred_at"].as_i64().ok_or("missing event time")?;
        // Allow whole-second precision and the disposable database host's clock skew.
        if time < *last || !(start - 5..=finish + 5).contains(&time) {
            return Err("event time is out of order or outside the fixture window");
        }
        *last = time;
    }
    Ok(())
}

fn require_keys(value: &Value, allowed: &[&str]) -> Result<(), String> {
    if value
        .as_object()
        .is_some_and(|fields| fields.keys().all(|key| allowed.contains(&key.as_str())))
    {
        Ok(())
    } else {
        Err("unexpected fixture field".into())
    }
}

fn name(value: &Value) -> Result<String, String> {
    value
        .as_str()
        .filter(|text| valid_name(text))
        .map(str::to_owned)
        .ok_or("invalid fixture name".into())
}

fn string_map(value: &Value) -> Result<BTreeMap<String, String>, String> {
    value
        .as_object()
        .ok_or("expected fixture mapping")?
        .iter()
        .map(|(key, value)| {
            if !valid_name(key) {
                return Err("invalid fixture key".into());
            }
            Ok((
                key.clone(),
                value
                    .as_str()
                    .ok_or("expected string mapping value")?
                    .to_owned(),
            ))
        })
        .collect()
}
