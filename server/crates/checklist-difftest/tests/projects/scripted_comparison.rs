use super::*;

pub(crate) async fn run(name: &str, script: &str) -> Value {
    let server = Server::start().await;
    let steps: Vec<Value> = serde_json::from_str(script).unwrap();
    let mut bindings = HashMap::new();
    let mut result = Map::new();
    for step in steps {
        let id = step["id"].as_str().unwrap();
        let method = step["method"].as_str().unwrap();
        let args = expand(&step["parameters"], &bindings);
        let reply = if step["caller"] == "worker" {
            server.worker_call(method, &args).await
        } else {
            server.invoke(method, &args).await
        };
        if step["code"].is_string() {
            result.insert(
                id.to_owned(),
                expected_error(name, id, &step, &reply, &bindings),
            );
            continue;
        }
        assert!(reply.get("error").is_none(), "3A {name}/{id}: {reply}");
        let mut observed = reply["data"].clone();
        assert!(observed.is_object(), "3A {name}/{id} has no result object");
        if let Some(id) = reply.get("command_id") {
            observed["command_id"] = id.clone();
        }
        capture_bindings(id, &step, &observed, &mut bindings);
        if let Some(paths) = step["compare"].as_array() {
            result.insert(
                id.to_owned(),
                json!(
                    paths
                        .iter()
                        .map(|path| select(&observed, &parts(path.as_str().unwrap())))
                        .collect::<Vec<_>>()
                ),
            );
        }
        if let Some(observations) = step["observe"].as_array() {
            let values = json!(
                observations
                    .iter()
                    .map(|path| select(&observed, &parts(path.as_str().unwrap())))
                    .collect::<Vec<_>>()
            );
            assert_eq!(values, expand(&step["expect"], &bindings), "3A {name}/{id}");
            result.insert(
                id.to_owned(),
                normalize(&values, &step["expect"], &bindings),
            );
        }
    }
    Value::Object(result)
}

fn expected_error(
    name: &str,
    id: &str,
    step: &Value,
    reply: &Value,
    bindings: &HashMap<String, Value>,
) -> Value {
    let code = step["code"].as_str().unwrap();
    assert_eq!(reply["error"]["code"], code, "3A {name}/{id}: {reply}");
    let mut error = json!({"code":code});
    if let Some(expected) = step.get("rust_details").or_else(|| step.get("details")) {
        let details = &reply["error"]["details"];
        assert_eq!(
            details,
            &expand(expected, bindings),
            "3A {name}/{id} details"
        );
        error["details"] = normalize(details, expected, bindings);
    }
    error
}

/// A step whose Rust refusal deliberately differs from the Swift reference keeps the
/// Swift value in `details` and names the Rust target in `rust_details`. The paired
/// gate checks the Swift trace against `details` and expects `rust_details` from Rust.
pub(crate) fn paired_expectation(script: &str, id: &str, swift: &Value) -> Value {
    let steps: Vec<Value> = serde_json::from_str(script).unwrap();
    let step = steps.iter().find(|step| step["id"] == id);
    let Some((step, target)) = step.and_then(|step| Some((step, step.get("rust_details")?))) else {
        return swift.clone();
    };
    assert_eq!(swift["details"], step["details"], "3A Swift {id} details");
    let mut expected = swift.clone();
    expected["details"] = target.clone();
    expected
}

fn capture_bindings(
    id: &str,
    step: &Value,
    observed: &Value,
    bindings: &mut HashMap<String, Value>,
) {
    if let Some(values) = step["bind"].as_object() {
        for (name, path) in values {
            let value = select(observed, &parts(path.as_str().unwrap()));
            assert!(!value.is_null(), "3A {id}: missing binding {name}");
            assert!(
                bindings.insert(name.clone(), value).is_none(),
                "duplicate 3A fixture binding: {name}"
            );
        }
    }
}

fn normalize(value: &Value, template: &Value, bindings: &HashMap<String, Value>) -> Value {
    if let Some(name) = template["$ref"].as_str() {
        assert_eq!(&bindings[name], value);
        return template.clone();
    }
    match (value, template) {
        (Value::Array(items), Value::Array(wanted)) => Value::Array(
            items
                .iter()
                .zip(wanted)
                .map(|(actual, template)| normalize(actual, template, bindings))
                .collect(),
        ),
        (Value::Object(items), Value::Object(wanted)) => Value::Object(
            items
                .iter()
                .map(|(key, value)| (key.clone(), normalize(value, &wanted[key], bindings)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn expand(value: &Value, bindings: &HashMap<String, Value>) -> Value {
    match value {
        Value::Object(fields) if fields.len() == 1 && fields.contains_key("$ref") => {
            bindings[fields["$ref"].as_str().unwrap()].clone()
        }
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| {
                    let key = key.strip_prefix("$key:").map_or_else(
                        || key.clone(),
                        |key| bindings[key].as_str().unwrap().to_owned(),
                    );
                    (key, expand(value, bindings))
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(|v| expand(v, bindings)).collect()),
        other => other.clone(),
    }
}

fn parts(path: &str) -> Vec<&str> {
    path.trim_start_matches('/').split('/').collect()
}

fn select(value: &Value, parts: &[&str]) -> Value {
    let Some((field, tail)) = parts.split_first() else {
        return value.clone();
    };
    if let Some(array) = value.as_array() {
        if *field == "*" {
            return json!(
                array
                    .iter()
                    .map(|value| select(value, tail))
                    .collect::<Vec<_>>()
            );
        }
        if let Ok(index) = field.parse::<usize>() {
            return select(&value[index], tail);
        }
    }
    select(&value[*field], tail)
}
