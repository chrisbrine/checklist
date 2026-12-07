use super::{Projection, RULES, control, unsafe_locator, whitespace};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

#[test]
fn rust_and_python_redact_the_same_locator_and_character_classes() {
    let module =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../checklist-difftest/src/move_verify");
    let verifier = r#"
import json, sys
from streams import REDACTION, private_locator, private_control, project_source
data = json.load(sys.stdin)
for ch, space, control in data['characters']:
    assert (ch in REDACTION['whitespace'], private_control(ch)) == (space, control), ord(ch)
for field, schema, value, removed in data['locators']:
    assert private_locator(field, value, schema) == removed, (field, schema, value)
assert project_source(data['review'], 'record') == data['review']
"#;
    let mut child = Command::new("python3")
        .args(["-B", "-c", verifier])
        .env("PYTHONPATH", module)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let review = super::super::parse(
        r#"{"url":"\u001cfile:///fictional/note.txt","bytes":1.25,"result":"pass"}"#,
    )
    .unwrap();
    let mut moved = review.clone();
    assert!(!super::super::project(&mut moved, Projection::Record));
    assert_eq!(moved, review);
    let (characters, locators) = matrix();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            &serde_json::to_vec(&json!({
                "characters": characters, "locators": locators, "review": moved,
            }))
            .unwrap(),
        )
        .unwrap();
    assert!(child.wait().unwrap().success());
}

fn matrix() -> (Vec<Value>, Vec<Value>) {
    let chars = (0..=0x9f)
        .filter_map(char::from_u32)
        .chain(RULES.whitespace.chars())
        .chain(['\u{200b}', '\u{feff}']);
    let mut characters = Vec::new();
    let mut locators = Vec::new();
    for ch in chars {
        characters.push(json!([ch, whitespace(ch), control(ch)]));
        locators.extend(locator_cases(ch));
    }
    (characters, locators)
}

fn locator_cases(ch: char) -> Vec<Value> {
    let inputs = [
        format!("{ch}FILE:///fictional/note.txt"),
        format!("{ch}/fictional/note.txt"),
        format!("{ch}DATA:text/plain,"),
        format!("{ch}BEARER "),
        format!("relative{ch}name?SIGNATURE=fixture"),
        format!("relative/{ch}name"),
    ];
    let mut output = Vec::new();
    for (name, schema) in [
        ("record", Projection::Record),
        ("event", Projection::Event),
        ("command", Projection::Command),
        ("backup", Projection::Backup),
        ("metadata", Projection::Metadata),
    ] {
        for field in RULES
            .locators
            .iter()
            .map(String::as_str)
            .chain(["stored_path", "other"])
        {
            output.extend(locator_inputs(&inputs, field, name, schema));
        }
    }
    output
}

fn locator_inputs<'a>(
    inputs: &'a [String],
    field: &'a str,
    name: &'a str,
    schema: Projection,
) -> impl Iterator<Item = Value> + 'a {
    inputs.iter().map(move |value| {
        let removed = unsafe_locator(field, schema, value);
        json!([field, name, value, removed])
    })
}
