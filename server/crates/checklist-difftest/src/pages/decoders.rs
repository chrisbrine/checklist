//! What a shared page of the Mac app does with an answer: the app passes on the listed names, and the decoder of the
//! page reads the rest or refuses all of it (CL-993). No comparison of names sees that a missing name does that.

use super::{below, shows};
use checklist_domain::browser_selector;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The path and the query of one read.
pub(super) type Asked<'a> = (&'a str, &'a BTreeMap<String, String>);
/// Reads the text of an answer for a scope, as the page calls it.
pub type Decoder = fn(&str, &str) -> Result<String, &'static str>;

/// The path of a read, and the decoder that the page takes for it: its name and itself. `~` is one project.
pub type Read = (&'static str, &'static str, Decoder);

/// Reads of a browser alone. The app has its own way for these.
const BROWSER: [(&str, &str); 2] = [
    ("projects", "decode_projects"),
    ("workspace/bootstrap", "decode_bootstrap"),
];

/// This build of the suites cannot read a number in a list with more than rows, because another crate turns on
/// `serde_json/arbitrary_precision`. The page itself can: a test of the app reads such an answer with the packaged decoder.
const UNREADABLE_HERE: &str = "projects/{project}/media/rounds/{id}/items";
const GROUP: &str = "workspace/overview/{group}";
const SUMMARY: &str = "workspace/overview/summary";

/// A name that is not listed goes with all below it.
fn listed(fields: &Value, place: &str, value: &Value) -> Value {
    let keep = |(name, child): (&String, &Value)| {
        let kept = || (name.clone(), listed(fields, &below(place, name), child));
        shows(fields, place, name).then(kept)
    };
    match value {
        Value::Object(members) => Value::Object(members.iter().filter_map(keep).collect()),
        Value::Array(rows) => rows.iter().map(|row| listed(fields, place, row)).collect(),
        _ => value.clone(),
    }
}

fn projects(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::Object(members) => {
            let own = members.get("project_id").and_then(Value::as_str);
            found.extend(own.map(str::to_owned));
            members.values().for_each(|child| projects(child, found));
        }
        Value::Array(rows) => rows.iter().for_each(|row| projects(row, found)),
        _ => (),
    }
}

/// The parts of the address that an answer has to repeat.
fn asked_for<'a>(
    path: &'a str,
    query: &'a BTreeMap<String, String>,
) -> Vec<(&'static str, Option<&'a str>)> {
    let asked = |name: &str| query.get(name).map(String::as_str);
    let parts: Vec<_> = path.split('/').collect();
    match parts.as_slice() {
        [_, _, "media", "rounds", round] => {
            let part = ["directions", "tickets"]
                .into_iter()
                .find(|name| query.contains_key(*name));
            vec![("parent_id", Some(*round)), ("part", part)]
        }
        [_, _, "media", "rounds", round, rest @ ..] => {
            let item = rest.get(1).copied().or_else(|| asked("item_id"));
            vec![("parent_id", Some(*round)), ("object_id", item)]
        }
        [_, _, "history" | "triages"] => {
            vec![("parent_id", asked("task_id").or_else(|| asked("triage_id")))]
        }
        [
            _,
            _,
            "tickets" | "requests" | "triages" | "messages" | "batches",
            id,
            rest @ ..,
        ] => vec![
            ("parent_id", Some(*id)),
            ("object_id", rest.get(1).copied()),
            ("kind", asked("kind")),
            ("answer_id", asked("answer")),
        ],
        ["agents", session, "received"] => vec![("parent_id", Some(*session))],
        ["agents"] => vec![("machine_id", asked("machine_id"))],
        ["workspace", "overview"] => {
            vec![(
                "surface",
                asked("surface").filter(|name| *name != "overview"),
            )]
        }
        _ => Vec::new(),
    }
}

/// What the page tells the decoder about its read.
pub(super) fn scope((path, query): Asked, data: &Value) -> Value {
    let own = path
        .strip_prefix("projects/")
        .and_then(|rest| rest.split('/').next());
    let project = own.or_else(|| query.get("project_id").map(String::as_str));
    let mut scope = Map::new();
    if let Some(project) = project {
        scope.insert(
            "project_id".to_owned(),
            json!(browser_selector::decode(project).unwrap()),
        );
    } else {
        let mut all = BTreeSet::new();
        projects(data, &mut all);
        scope.insert("allowed_projects".to_owned(), json!(all));
    }
    let given = asked_for(path, query).into_iter();
    scope.extend(given.filter_map(|(name, value)| Some((name.to_owned(), json!(value?)))));
    Value::Object(scope)
}

/// The page asks for a ticket by its ID. Only other clients ask by its key, such as `ID-9`.
fn has_key(path: &str) -> bool {
    let is_key = |part: &str| {
        part.split_once('-').is_some_and(|(prefix, number)| {
            prefix.bytes().all(|byte| byte.is_ascii_uppercase()) && number.parse::<u64>().is_ok()
        })
    };
    path.split('/').any(is_key)
}

/// A group of Overview has a decoder of its own.
fn is_group(asked: Asked) -> bool {
    let surface = asked.1.get("surface");
    asked.0 == "workspace/overview" && surface.is_some_and(|name| name != "overview")
}

/// Whether a path of the table stands for this one.
fn names(read: &str, path: &str) -> bool {
    let read = read.replace('~', "projects/{project}");
    let same =
        |(name, part): (&str, &str)| name == part || name.starts_with('{') && path != SUMMARY;
    read.split('/').count() == path.split('/').count()
        && read.split('/').zip(path.split('/')).all(same)
}

/// The name of the decoder that a page takes for this address. `None`: no page asks for it.
pub(super) fn name(reads: &[Read], asked: Asked) -> Option<&'static str> {
    if has_key(asked.0) {
        return None;
    }
    let path = if is_group(asked) { GROUP } else { asked.0 };
    let own = reads.iter().map(|(read, name, _)| (*read, *name));
    let mut all = own.chain(BROWSER);
    all.find(|(read, _)| names(read, path))
        .map(|(_, name)| name)
}

/// Whether the page can read this answer, whole and with the names that the app passes on. `None`: not a read of the page.
pub(super) fn read(
    decoders: &[Read],
    read: &Value,
    fields: &Value,
    asked: Asked,
    data: &Value,
) -> Option<[bool; 2]> {
    let path = read["path"].as_str().unwrap();
    if path == UNREADABLE_HERE || has_key(asked.0) {
        return None;
    }
    let path = if is_group(asked) { GROUP } else { path };
    let path = path.replace("projects/{project}", "~");
    let found = decoders.iter().find(|(name, ..)| *name == path);
    let (.., decode) =
        found.unwrap_or_else(|| panic!("Say which decoder of the page reads {path}"));
    let scope = scope(asked, data).to_string();
    let reads = |data: &Value| decode(&json!({ "data": data }).to_string(), &scope).is_ok();
    Some([reads(data), reads(&listed(fields, "", data))])
}
