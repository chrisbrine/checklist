//! Compares the names in the server's real answers with the shared pages of the Mac app (CL-993).
//! `page-names.json` says what each page reads, shows and leaves out on purpose, and a test of the app keeps it equal
//! to the app. Each suite sends its answers through `check`, so a new field fails until somebody has decided about it.

use decoders::Asked;
pub use decoders::{Decoder, Read};
use reqwest::Url;
use serde_json::{Value, json};
use std::collections::BTreeMap;

mod answers;
mod decoders;
mod recorded;

/// The suites that read their `examples`.
const SUITES: [&str; 6] = [
    "browser_media_review",
    "browser_requests",
    "browser_ticket_records",
    "browser_tickets",
    "browser_workspace_overview",
    "browser_workspace_people",
];

/// What the suites know about the shared pages. They hold the files and the decoders themselves, so that a change of one of
/// these selects them.
pub struct Pages {
    pages: BTreeMap<String, Value>,
    answers: BTreeMap<String, Value>,
    decoders: &'static [Read],
}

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

/// As `DesktopProjection` does it. A name is listed alone, with the record that holds it, or with that and the one above.
/// `place`: those two records, such as `needs_pickup.rows`.
fn shows(fields: &Value, place: &str, name: &str) -> bool {
    let parent = place.rsplit('.').next().unwrap_or_default();
    lists(fields, name)
        || lists(fields, &format!("{parent}.{name}"))
        || lists(fields, &format!("{place}.{name}"))
}

fn below(place: &str, name: &str) -> String {
    let parent = place.rsplit('.').next().unwrap_or_default();
    format!("{parent}.{name}")
}

fn undecided(page: &Value, reads: &[&Value], place: &str, value: &Value) -> Vec<String> {
    let member = |(name, child): (&String, &Value)| {
        let own = below(place, name);
        let shown =
            |read: &&Value| shows(read.get("fields").unwrap_or(&page["fields"]), place, name);
        match page["unused"].get(name) {
            _ if reads.iter().any(shown) => undecided(page, reads, &own, child),
            Some(_) => Vec::new(),
            None => vec![own],
        }
    };
    let row = |row| undecided(page, reads, place, row);
    match value {
        Value::Object(members) => members.iter().flat_map(member).collect(),
        Value::Array(rows) => rows.iter().flat_map(row).collect(),
        _ => Vec::new(),
    }
}

impl Pages {
    /// `names` and `answers`: `page-names.json` and `page-answers.json`. `decoders`: the one that the page takes for each read.
    pub fn new(names: &str, answers: &str, decoders: &'static [Read]) -> Self {
        let part = |file: &str, name: &str| {
            let mut file: Value = serde_json::from_str(file).unwrap();
            serde_json::from_value(file[name].take()).unwrap()
        };
        Self {
            pages: part(names, "pages"),
            answers: part(answers, "answers"),
            decoders,
        }
    }

    /// The tests of the app read the stored answer of this example. So it has to look like the answer of today.
    pub fn kept(&self, suite: &str, address: &str, project: &str, body: &Value) {
        answers::compare(&self.answers, suite, address, project, body);
    }

    /// The decoder of the page takes the answer whole, as a browser gets it, and with the names that the app passes on.
    fn readable(&self, name: &str, read: &Value, asked: Asked, data: &Value) {
        let page = &self.pages[name];
        let fields = read.get("fields").unwrap_or(&page["fields"]);
        let Some([whole, sent]) = decoders::read(self.decoders, read, fields, asked, data) else {
            return;
        };
        let path = asked.0;
        assert!(
            whole,
            "The decoder of the page `{name}` refuses {path}: {data}"
        );
        let left_out = undecided(&json!({ "fields": fields }), &[read], "", data);
        assert!(
            sent,
            "The app leaves out a name of {path} that the decoder of the page `{name}` needs, so the page gets nothing. \
         List it in its fields in apps/macos and in page-names.json. Left out: {left_out:?}"
        );
    }

    /// `address`: the path with its query, with or without the server and the owner-web prefix.
    pub fn check(&self, address: &str, body: &Value) {
        let url = Url::parse("https://server/").unwrap();
        let url = url.join(address).unwrap();
        let path = url.path().trim_start_matches("/v1/owner/web");
        let path = path.trim_start_matches("/v1/");
        let query = url.query_pairs().into_owned().collect();
        if !body["data"].is_object() {
            return;
        }
        let own = url
            .query()
            .map_or_else(|| path.to_owned(), |query| format!("{path}?{query}"));
        recorded::write(self.decoders, (path, &query), &own, body);
        for name in self.pages.keys() {
            self.check_page(name, (path, &query), &body["data"]);
        }
    }

    fn check_page(&self, name: &str, asked: Asked, data: &Value) {
        let page = &self.pages[name];
        let reads = page["reads"].as_array().unwrap().iter();
        let reads: Vec<_> = reads
            .filter(|read| covers(read, asked.0, asked.1))
            .collect();
        if reads.is_empty() {
            return;
        }
        let found = undecided(page, &reads, "", data);
        assert!(
            found.is_empty(),
            "The Mac page `{name}` reads {}, and nobody has decided about {found:?}. Show each name (its field list in \
             apps/macos) or leave it out on purpose (`unusedFields`), and write it into page-names.json.",
            asked.0
        );
        for read in reads {
            self.readable(name, read, asked, data);
        }
    }

    /// The addresses that this suite has to read, each as the app asks, and whether the answer is plain text.
    pub fn examples(&self, suite: &str, project: &str) -> Vec<(String, bool)> {
        let text = |read: &Value, key: &str| read[key].as_str().unwrap().to_owned();
        let reads = self
            .pages
            .values()
            .flat_map(|page| page["reads"].as_array());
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
}
