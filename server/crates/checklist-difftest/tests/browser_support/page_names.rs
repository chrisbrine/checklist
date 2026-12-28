//! Compares the names in the server's real answers with the shared pages of the Mac app (CL-993).
//! `page-names.json` says what each page reads, shows and leaves out on purpose, and a test of the app keeps it equal
//! to the app. Each suite sends its answers through `check`, so a new field fails until somebody has decided about it.

use reqwest::Url;
use serde_json::Value;
use std::{collections::BTreeMap, sync::LazyLock};

/// The suites that read their `examples`.
const SUITES: [&str; 6] = [
    "browser_media_review",
    "browser_requests",
    "browser_ticket_records",
    "browser_tickets",
    "browser_workspace_overview",
    "browser_workspace_people",
];

static PAGES: LazyLock<BTreeMap<String, Value>> = LazyLock::new(|| {
    let file = include_str!("../../../../../apps/macos/Tests/Shared/page-names.json");
    let mut contract: Value = serde_json::from_str(file).unwrap();
    serde_json::from_value(contract["pages"].take()).unwrap()
});

fn lists(names: &Value, name: &str) -> bool {
    let names = names.as_array().map_or(&[][..], Vec::as_slice);
    names.iter().any(|one| one == name)
}

/// Whether the page reads this record. The rows that an address chooses do not matter: a field that only another filter
/// shows today can stand on the rows of this page tomorrow. That is how `task_key` closed Media review.
fn covers(read: &Value, path: &str, query: &BTreeMap<String, String>) -> bool {
    let listed = read["path"].as_str().unwrap().split('/');
    let same = |(name, part): (&str, &str)| name == part || name.starts_with('{');
    // `more`, `view` and another `surface` ask for another record.
    let asks = |name: &&str| !query.contains_key(*name) || lists(&read["query"], name);
    let surface = query.get("surface").map_or("", String::as_str);
    read["text"] != true
        && listed.clone().count() == path.split('/').count()
        && listed.zip(path.split('/')).all(same)
        && ["more", "view"].iter().all(asks)
        && (read["surface"].is_null() || lists(&read["surface"], surface))
}

fn undecided(page: &Value, reads: &[&Value], parent: &str, value: &Value) -> Vec<String> {
    let member = |(name, child): (&String, &Value)| {
        let full = format!("{parent}.{name}");
        let shows = |read: &&Value| {
            let fields = read.get("fields").unwrap_or(&page["fields"]);
            lists(fields, name) || lists(fields, &full)
        };
        match page["unused"].get(name) {
            _ if reads.iter().any(shows) => undecided(page, reads, name, child),
            Some(_) => Vec::new(),
            None => vec![full],
        }
    };
    let row = |row| undecided(page, reads, parent, row);
    match value {
        Value::Object(members) => members.iter().flat_map(member).collect(),
        Value::Array(rows) => rows.iter().flat_map(row).collect(),
        _ => Vec::new(),
    }
}

/// `address`: the path with its query, with or without the server and the owner-web prefix.
pub(crate) fn check(address: &str, body: &Value) {
    let url = Url::parse("https://server/").unwrap();
    let url = url.join(address).unwrap();
    let path = url.path().trim_start_matches("/v1/owner/web");
    let path = path.trim_start_matches("/v1/");
    let query = url.query_pairs().into_owned().collect();
    for (name, page) in &*PAGES {
        let reads = page["reads"].as_array().unwrap().iter();
        let reads: Vec<_> = reads.filter(|read| covers(read, path, &query)).collect();
        let found = match reads.as_slice() {
            [] => Vec::new(),
            reads => undecided(page, reads, "", &body["data"]),
        };
        assert!(
            found.is_empty(),
            "The Mac page `{name}` reads {path}, and nobody has decided about {found:?}. Show each name (its field \
             list in apps/macos) or leave it out on purpose (`unusedFields`), and write it into page-names.json."
        );
    }
}

/// The addresses that this suite has to read, each as the app asks, and whether the answer is plain text.
pub(crate) fn examples(suite: &str, project: &str) -> Vec<(String, bool)> {
    let text = |read: &Value, key: &str| read[key].as_str().unwrap().to_owned();
    let reads = PAGES.values().flat_map(|page| page["reads"].as_array());
    let reads: Vec<_> = reads.flatten().collect();
    let mut suites = reads.iter().map(|read| text(read, "suite"));
    assert!(suites.all(|name| SUITES.contains(&name.as_str())));
    let own = reads.iter().filter(|read| read["suite"] == suite);
    let address = |read: &Value| "/v1/".to_owned() + &text(read, "example");
    own.map(|read| {
        (
            address(read).replace("{project}", project),
            read["text"] == true,
        )
    })
    .collect()
}
