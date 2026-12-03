use super::wire_filter;
use crate::assembly::{Assembly, send};
use reqwest::{RequestBuilder, StatusCode, header};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

mod seed;

pub(super) async fn run(server: &Assembly, name: &str, fixture: &str) {
    let started = std::time::Instant::now();
    server
        .db
        .store
        .prepare_event_window()
        .await
        .expect("prepare fixture event window");
    let mut transcript = Map::new();
    let steps: Vec<Value> = serde_json::from_str(fixture).expect("existing paired 3A fixture");
    let mut bindings = BTreeMap::new();
    for step in steps {
        let id = step["id"].as_str().unwrap();
        let method = step["method"].as_str().unwrap();
        let mut args = expand(&step["parameters"], &bindings);
        let project = args.as_object_mut().unwrap().remove("project_id");
        let project = project.as_ref().and_then(Value::as_str);
        let (status, value) = execute_step(server, id, method, project, &args).await;
        if let Some(failure) = expected_error(id, status, &value, &step, &bindings) {
            transcript.insert(id.to_owned(), failure);
            continue;
        }
        assert_eq!(status, StatusCode::OK, "{id} ({method})");
        assert!(value["error"].is_null(), "{id}");
        let mut data = value["data"].clone();
        if let Some(command) = value["command_id"].as_str() {
            data["command_id"] = json!(command);
        }
        bind_fields(id, &data, &step, &mut bindings);
        observe_fields(id, &data, &step, &bindings, &mut transcript);
        check_absent_fields(id, &data, &step);
    }
    if let Some(reference) = crate::assembly::reference::paired(name) {
        let paired = reference
            .as_object()
            .expect("registered paired Swift scenario");
        for (step, expected) in paired {
            assert_eq!(
                transcript.get(step),
                Some(expected),
                "{name}/{step}: first differing Swift step"
            );
        }
        assert_eq!(transcript.len(), paired.len(), "{name} step count");
    }
    println!(
        "3I/3A {name}, fixture SHA-256 {}, Rust {:?}",
        checklist_domain::project_transfer::sha256(fixture.as_bytes()),
        started.elapsed()
    );
}

async fn execute_step(
    server: &Assembly,
    id: &str,
    method: &str,
    project: Option<&str>,
    args: &Value,
) -> (StatusCode, Value) {
    if method.starts_with("fixture_") {
        let data = seed::seed_observation(server, method, project, args).await;
        return (StatusCode::OK, json!({"data":data}));
    }
    let reply = if let Some(read) = project_read(server, method, project, args) {
        send(read).await
    } else {
        server.owner_command(method, project, args).await
    };
    let status = reply.status();
    let location = reply.headers().get(header::LOCATION).cloned();
    let body = crate::assembly::response_bytes(reply).await;
    let value: Value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| panic!("{id} returned non-JSON HTTP {status} for {method}"));
    if status == StatusCode::ACCEPTED {
        let operation = value["operation_id"]
            .as_str()
            .expect("original operation ID");
        assert_eq!(
            location.unwrap().to_str().unwrap(),
            format!("/v1/operations/{operation}")
        );
        let (_, terminal) = server
            .wait_operation(&server.db.owner, operation, project, "20")
            .await;
        assert_ne!(
            terminal["wait"]["finished"], false,
            "{id} operation timed out"
        );
        let outcome = if terminal["error"].is_null() {
            StatusCode::OK
        } else {
            StatusCode::CONFLICT
        };
        (outcome, terminal)
    } else {
        (status, value)
    }
}

fn expected_error(
    id: &str,
    status: StatusCode,
    value: &Value,
    step: &Value,
    bindings: &BTreeMap<String, Value>,
) -> Option<Value> {
    let code = step["code"].as_str()?;
    assert!(!status.is_success(), "{id} incorrectly succeeded");
    assert_eq!(value["error"]["code"], code, "{id}");
    let mut failure = json!({"code":value["error"]["code"]});
    if let Some(details) = step.get("details") {
        assert_eq!(
            value["error"].get("details"),
            Some(&expand(details, bindings)),
            "{id}"
        );
        failure["details"] = details.clone();
    }
    Some(failure)
}

fn bind_fields(id: &str, data: &Value, step: &Value, bindings: &mut BTreeMap<String, Value>) {
    if let Some(definitions) = step["bind"].as_object() {
        for (name, path) in definitions {
            let selected = required_field(data, path, id);
            assert!(!selected.is_null(), "{id} null fixture binding {name}");
            assert!(
                bindings.insert(name.clone(), selected).is_none(),
                "{id} duplicated binding {name}"
            );
        }
    }
}

fn observe_fields(
    id: &str,
    data: &Value,
    step: &Value,
    bindings: &BTreeMap<String, Value>,
    transcript: &mut Map<String, Value>,
) {
    if let Some(compare) = step["compare"].as_array() {
        let values = compare
            .iter()
            .map(|path| required_field(data, path, id))
            .collect();
        transcript.insert(id.to_owned(), Value::Array(values));
    }
    if let Some(observe) = step["observe"].as_array() {
        let expected = expand(&step["expect"], bindings);
        assert_eq!(Some(observe.len()), expected.as_array().map(Vec::len));
        for (index, path) in observe.iter().enumerate() {
            let path = path.as_str().expect("fixture JSON path");
            assert_eq!(
                select(data, path).as_ref(),
                Some(&expected[index]),
                "{id} diverges at {path}"
            );
        }
        // Equality above proves these declared symbolic values match.
        transcript.insert(id.to_owned(), step["expect"].clone());
    }
}

fn check_absent_fields(id: &str, data: &Value, step: &Value) {
    if let Some(paths) = step["absent"].as_array() {
        for path in paths {
            let path = path.as_str().expect("literal fixture JSON pointer");
            assert!(!path.split('/').any(|field| field == "*"));
            assert!(
                data.pointer(path).is_none(),
                "{id} expected {path} to be absent"
            );
        }
    }
}

fn project_read(
    server: &Assembly,
    method: &str,
    project: Option<&str>,
    args: &Value,
) -> Option<RequestBuilder> {
    let scoped = || format!("/v1/projects/{}", project.expect("fixture project scope"));
    let mut filter = args.as_object().unwrap().clone();
    let path = match method {
        "task_list" if project.is_none() => "/v1/tickets".to_owned(),
        "task_list" => format!("{}/tickets", scoped()),
        "task_get" => {
            let task = filter
                .remove("task_id")
                .or_else(|| filter.remove("key"))
                .unwrap();
            format!("{}/tickets/{}", scoped(), task.as_str().unwrap())
        }
        "relation_list" => match filter.remove("task_id").or_else(|| filter.remove("key")) {
            Some(task) => format!("{}/tickets/{}/relations", scoped(), task.as_str().unwrap()),
            None => format!("{}/relations", scoped()),
        },
        "taxonomy_get" => format!("{}/taxonomy", scoped()),
        "epic_list" => format!("{}/epics", scoped()),
        "policy_get" => format!("{}/policy", scoped()),
        "project_list" => "/v1/projects".into(),
        _ => return None,
    };
    if method == "task_list"
        && let Some(view) = filter.remove("view")
    {
        filter.insert("filter".into(), json!(wire_filter(&view)));
    }
    let fields: Vec<_> = filter
        .into_iter()
        .map(|(key, value)| {
            let text = match value {
                Value::String(text) => text,
                value => value.to_string(),
            };
            (key, text)
        })
        .collect();
    let request = server.get_query(&path, &server.db.owner, &fields);
    if method == "task_list" {
        // Match the Mac client's URLComponents encoding for ticket searches.
        let encoded = request.build().expect("encode ticket query fields");
        if let Some(query) = encoded.url().query() {
            return Some(server.get(
                &format!("{path}?{}", query.replace('+', "%20")),
                &server.db.owner,
            ));
        }
        return Some(server.get(&path, &server.db.owner));
    }
    Some(request)
}

fn expand(template: &Value, bindings: &BTreeMap<String, Value>) -> Value {
    match template {
        Value::Array(items) => {
            Value::Array(items.iter().map(|value| expand(value, bindings)).collect())
        }
        Value::Object(fields) => {
            if let Some(reference) = fields.get("$ref") {
                assert_eq!(fields.len(), 1);
                return bindings[reference.as_str().expect("fixture reference")].clone();
            }
            Value::Object(
                fields
                    .iter()
                    .map(|(key, value)| {
                        let key = key
                            .strip_prefix("$key:")
                            .map(|key| bindings[key].as_str().unwrap().to_owned())
                            .unwrap_or_else(|| key.clone());
                        (key, expand(value, bindings))
                    })
                    .collect(),
            )
        }
        other => other.clone(),
    }
}

fn required_field(value: &Value, path: &Value, step: &str) -> Value {
    let path = path.as_str().expect("fixture JSON pointer");
    select(value, path).unwrap_or_else(|| panic!("{step}: missing {path}"))
}

fn select(value: &Value, path: &str) -> Option<Value> {
    let wildcard = path
        .split_once("/*/")
        .map(|(prefix, _)| prefix)
        .or_else(|| path.strip_suffix("/*"));
    if let Some(prefix) = wildcard {
        let suffix = &path[prefix.len() + 2..];
        return value
            .pointer(prefix)?
            .as_array()?
            .iter()
            .map(|item| select(item, suffix))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array);
    }
    value.pointer(path).cloned()
}

pub(super) fn paired_project_fixture_expands_only_declared_references() {
    let bindings = BTreeMap::from([("task".to_owned(), json!("expected-id"))]);
    let template =
        json!({"$key:task":{"$ref":"task"},"literal":"task","items":[{"id":"a"},{"id":"b"}]});
    let actual = expand(&template, &bindings);
    assert_eq!(actual["expected-id"], "expected-id");
    assert_eq!(actual["literal"], "task");
    assert_eq!(select(&actual, "/items/*/id"), Some(json!(["a", "b"])));
}

pub(super) fn paired_project_fixture_distinguishes_null_from_absence() {
    let data = json!({"null": null, "items": [{"id": null}, {}]});
    assert_eq!(select(&data, "/null"), Some(Value::Null));
    assert_eq!(select(&data, "/missing"), None);
    assert_eq!(select(&data, "/items/*/id"), None);
}
