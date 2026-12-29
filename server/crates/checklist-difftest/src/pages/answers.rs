//! Compares the real answers that the tests of the Mac app use with those of today (CL-993). The app reads each of them with
//! its own checks, and the packaged page with its decoder. So a change of the server reaches both.

use checklist_domain::browser_selector;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Only the names and the kinds of the values count, because times and digests differ in each run.
pub(super) fn compare(
    answers: &BTreeMap<String, Value>,
    suite: &str,
    address: &str,
    project: &str,
    body: &Value,
) {
    let example = address
        .trim_start_matches("/v1/")
        .replace(project, "{project}");
    let example = format!("{suite} {example}");
    let now = short(&body["data"]);
    let line = json!({"project": browser_selector::decode(project), "data": now});
    assert!(
        answers
            .get(&example)
            .is_some_and(|kept| shape(&kept["data"]) == shape(&now)),
        "The server answers {example} in another way than page-answers.json. If that is meant, write this line there:\n    \
         \"{example}\": {line},"
    );
}

/// The long lists and texts of the fixtures show nothing more to a page.
fn short(value: &Value) -> Value {
    match value {
        Value::Object(members) => {
            let member = |(name, child): (&String, &Value)| {
                let few = matches!(name.as_str(), "options" | "choice_ids");
                let rows = child.as_array().filter(|_| few);
                let child = rows.map_or_else(
                    || short(child),
                    |rows| rows.iter().take(3).map(short).collect(),
                );
                (name.clone(), child)
            };
            Value::Object(members.iter().map(member).collect())
        }
        Value::Array(rows) => rows.iter().map(short).collect(),
        Value::String(text) if text.len() == 1_000 => json!(text[..20]),
        _ => value.clone(),
    }
}

/// Each place of a value with its kind.
fn shape(value: &Value) -> BTreeSet<String> {
    let below = |name: &str, child: &Value| {
        let places = shape(child).into_iter();
        places
            .map(|place| format!("{name}.{place}"))
            .collect::<Vec<_>>()
    };
    match value {
        Value::Object(members) => members
            .iter()
            .flat_map(|(name, child)| below(name, child))
            .collect(),
        Value::Array(rows) => rows
            .iter()
            .flat_map(|row| below("[]", row))
            .chain(["list".to_owned()])
            .collect(),
        Value::String(_) => BTreeSet::from(["text".to_owned()]),
        Value::Number(_) => BTreeSet::from(["number".to_owned()]),
        Value::Bool(_) => BTreeSet::from(["flag".to_owned()]),
        Value::Null => BTreeSet::from(["nothing".to_owned()]),
    }
}
