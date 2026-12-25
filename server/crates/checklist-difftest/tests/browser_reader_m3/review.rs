//! CL-825: what the Media review page gets beside the files of a take, and who gets it.

use super::{Browser, Fixture, Method, PROJECT, net, objects, reader};
use crate::fixtures::OTHER_PROJECT;
use checklist_domain::identity::Digest;
use checklist_store_identity::browser::BrowserGrantChange;
use serde_json::{Value, json};
use uuid::Uuid;

const ROUTE: &str = "/v1/workspace?surface=requests&owner_inbox_kind=media";
const MARKUP: &str = "<img src=x onerror=alert(1)> The hands stop too high.";

pub(super) async fn check(f: &Fixture, browser: &Browser<'_>) {
    let mut files = Vec::new();
    for project in [PROJECT, OTHER_PROJECT] {
        files.push(seed(f, project).await);
    }
    let rows = rows(browser).await;
    assert!(rows.iter().all(|row| row["project_id"] == PROJECT));
    assert_whole(&rows, &files[0]);
    assert_own_slot(&rows, &files[0]);
    assert_order(&rows, &files[0]);
    assert_choice(&rows, &files[0]);
    assert_twice(&rows, &files[0]);
    assert_kept(&rows, &files[0]);
    assert_counts(browser).await;
    assert_readers(f, browser).await;
}

/// CL-877: the tab of the project counts the rounds that wait, not their items, and the types that are turned on.
async fn assert_counts(browser: &Browser<'_>) {
    let page = net::body(browser.request(Method::GET, ROUTE)).await;
    let rows = page["data"]["rows"].as_array().unwrap();
    let rounds: std::collections::BTreeSet<_> = rows
        .iter()
        .map(|row| row["round_id"].as_str().unwrap())
        .collect();
    assert!(rounds.len() > 1 && rounds.len() < rows.len());
    assert_eq!(page["data"]["review_count"], rounds.len().to_string());
    assert_eq!(page["data"]["review_type_count"], "1");
    let requests = net::body(browser.request(Method::GET, "/v1/workspace?surface=requests")).await;
    assert!(requests["data"].get("review_count").is_none());
}

fn assert_whole(rows: &[Value], [take, sheet, earlier, ..]: &[Uuid; 5]) {
    let whole = find(rows, "whole");
    assert_eq!(whole["review"]["frame_rate"], 12.0);
    assert_eq!(whole["review"]["round_title"], "Round list");
    assert_eq!(whole["review"]["candidates"], 1);
    let advice = json!({"disposition":"needs_look","note":MARKUP,"source":"check"});
    assert_eq!(whole["review"]["suggestion"], advice);
    assert_eq!(place(whole, take), json!([null, null]));
    let slot = json!({"place":1,"label":"Model sheet"});
    assert_eq!(place(whole, sheet), json!([null, slot]));
    let slot = json!({"place":3,"label":"Earlier take"});
    assert_eq!(place(whole, earlier), json!([null, slot]));
}

fn assert_own_slot(rows: &[Value], [.., first, _]: &[Uuid; 5]) {
    // The first layout names the slot of the take itself, the second one does not.
    assert_eq!(own(find(rows, "whole")), json!([true, false, false]));
    assert_eq!(own(find(rows, "choice")), json!([null, null]));
    // One file in three slots, and only the middle one is that of the take. Its last slot says the rest.
    let both = find(rows, "both");
    assert_eq!(own(both), json!([true]));
    let slot = json!({"place":1,"label":"Model sheet"});
    assert_eq!(place(both, first), json!([null, slot]));
}

/// What the row says of each file: whether it stands in the slot of the take itself.
fn own(row: &Value) -> Value {
    let files = row["originals"].as_array().unwrap().iter();
    files.map(|file| file["take"].clone()).collect()
}

fn assert_choice(rows: &[Value], [.., first, second]: &[Uuid; 5]) {
    // The flag is dismissed, so the older suggestion of the Draft is the current one.
    let choice = find(rows, "choice");
    assert_eq!(choice["review"]["frame_rate"], 8.0);
    assert_eq!(choice["review"]["candidates"], 2);
    assert_eq!(choice["review"]["suggestion"]["disposition"], "accepted");
    let note = choice["review"]["suggestion"]["note"].as_str().unwrap();
    assert_eq!(note.chars().count(), 4000);
    assert_eq!(place(choice, first), json!([1, null]));
    assert_eq!(place(choice, second), json!([2, null]));
}

fn assert_twice(rows: &[Value], [.., first, second]: &[Uuid; 5]) {
    // One file in two candidates: its first place, and what its last slot says.
    let twice = find(rows, "twice");
    let slot = json!({"place":1,"label":"Earlier take"});
    assert_eq!(place(twice, first), json!([1, slot]));
    assert_eq!(place(twice, second), json!([2, null]));
    let rate = twice["review"]["frame_rate"].as_f64().unwrap();
    assert!((rate - 24_000.0 / 1_001.0).abs() < 1e-9, "{rate}");

    let bare = find(rows, "bare");
    assert_eq!(bare["review"]["frame_rate"], 8.0);
    assert!(bare["review"]["suggestion"].is_null());
    assert_eq!(bare["originals"], json!([]));
    assert_eq!(bare["review"]["candidates"], 0);
}

/// CL-889: a successor shows a take of its predecessor, so the take names another item.
fn assert_kept(rows: &[Value], [_, sheet, .., first, _]: &[Uuid; 5]) {
    let kept = find(rows, "kept");
    let slot = json!({"place":1,"label":"Model sheet"});
    let shown = json!([
        kept["review"]["candidates"],
        place(kept, first),
        place(kept, sheet)
    ]);
    assert_eq!(shown, json!([1, [null, null], [null, slot]]));
    assert_eq!(kept["originals"][0]["take"], true);
}

/// The same capabilities that open the files open the review. Another project's reader gets neither.
async fn assert_readers(f: &Fixture, browser: &Browser<'_>) {
    let media = ["projects_read", "needs_you_read", "media_read"];
    let without = reader(f, PROJECT, &media[..2]).await;
    let page = rows(&Browser {
        http: browser.http,
        reader: &without,
    })
    .await;
    let whole = find(&page, "whole");
    assert!(whole.get("review").is_none() && whole.get("originals").is_none());
    let other = reader(f, OTHER_PROJECT, &media).await;
    let page = rows(&Browser {
        http: browser.http,
        reader: &other,
    })
    .await;
    assert_eq!(page.len(), 6);
    assert!(page.iter().all(|row| row["project_id"] == OTHER_PROJECT));
    let note = &find(&page, "whole")["review"]["suggestion"]["note"];
    assert_eq!(note, MARKUP);
}

async fn reader(f: &Fixture, project: &str, capabilities: &[&str]) -> reader::Reader {
    let mut reader = reader::enroll_all(f).await;
    let mut scope = reader.set_scope(1);
    scope.projects = [PROJECT, OTHER_PROJECT]
        .iter()
        .map(|id| BrowserGrantChange {
            project_id: (*id).into(),
            capabilities: serde_json::from_value(if *id == project {
                json!(capabilities)
            } else {
                json!(["projects_read"])
            })
            .unwrap(),
            expected_generation: Some(1),
        })
        .collect();
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    reader.session = checklist_domain::identity::encode_secret(
        &Digest::hash(reader.credentials.issuer_id.as_bytes()).as_bytes()[..16],
    );
    reader
}

async fn rows(browser: &Browser<'_>) -> Vec<Value> {
    let page = net::body(browser.request(Method::GET, ROUTE)).await;
    let rows = page["data"]["rows"].as_array().unwrap();
    let seeded = |row: &&Value| row["title"].as_str().unwrap().starts_with("review ");
    rows.iter().filter(seeded).cloned().collect()
}

fn find<'a>(rows: &'a [Value], name: &str) -> &'a Value {
    let title = format!("review {name}");
    rows.iter().find(|row| row["title"] == title).unwrap()
}

/// The files stand by candidate and then as the candidate lists them, as in the owner's own item read.
/// The IDs of the test files run the other way.
fn assert_order(rows: &[Value], files: &[Uuid; 5]) {
    let mut ids = files.to_vec();
    ids.sort_unstable();
    ids.reverse();
    assert_eq!(ids, files);
    for (name, files) in [
        ("whole", &files[..3]),
        ("choice", &files[3..]),
        ("twice", &files[3..]),
    ] {
        let listed = find(rows, name)["originals"].as_array().unwrap().iter();
        let listed: Vec<_> = listed.map(|file| file["reference_id"].clone()).collect();
        assert_eq!(json!(listed), json!(files), "{name}");
    }
}

fn place(row: &Value, file: &Uuid) -> Value {
    let files = row["originals"].as_array().unwrap();
    let id = file.to_string();
    let file = files
        .iter()
        .find(|file| file["reference_id"] == id)
        .unwrap();
    json!([file["candidate"], file["reference"]])
}

/// One Draft round per layout: the list of references, and the older single reference.
async fn seed_rounds(records: &Records<'_>) {
    let slots = json!([{"id":"take","kind":"video"},{"id":"model_sheet","kind":"image"},
        {"id":"art","kind":"image","label":"Concept art"},{"id":"reference","kind":"video","label":"Earlier take"}]);
    let list = json!({"kind":"video_compare","primary_slot_id":"take","review_in_draft":true,
        "reference_slot_ids":["model_sheet","art","reference"],"frame_rate_field_id":"fps"});
    let single = json!({"kind":"video_compare","review_in_draft":true,
        "reference_slot_id":"reference","frame_rate":8});
    for (name, layout) in [("list", list), ("single", single)] {
        let definition = json!({"schema":{"layout":layout,"slots":slots}});
        let (kind, round) = (records.id("type", name), records.id("round", name));
        let revision = records.id("definition", name);
        let adopted = json!({"adopted_revision_id":revision,"enabled":name == "list"});
        records.add("media_review_type", &kind, None, adopted).await;
        records
            .add("media_review_type_revision", &revision, None, definition)
            .await;
        let dismissed = json!({"flag":{"target_id":records.id("target","choice")}});
        let body = json!({"type_revision_id":revision,"dismissed_suggestions":dismissed,
            "title":format!("Round {name}")});
        records
            .add("media_round", &round, Some([&kind, "", ""]), body)
            .await;
    }
}

/// An item without a take, and one of a successor.
async fn seed_edges(records: &Records<'_>, [take, sheet]: [Uuid; 2]) {
    records.item("bare", "single", &json!([]), json!({})).await;
    let kept = json!([[["take", take], ["model_sheet", sheet]]]);
    records.item("kept", "list", &kept, json!({})).await;
}

async fn seed(f: &Fixture, project: &str) -> [Uuid; 5] {
    let records = Records { f, project };
    seed_rounds(&records).await;
    let mut files = Vec::new();
    for at in 0..5 {
        files.push(records.file(&format!("clip-{at}.mp4")).await);
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    let [take, sheet, earlier, first, second] = files.try_into().unwrap();
    let whole = json!([[
        ["take", take],
        ["model_sheet", sheet],
        ["reference", earlier]
    ]]);
    let fps = json!({"fps":"12","frame_rate":30});
    records.item("whole", "list", &whole, fps).await;
    let advice = [
        ("accepted", "agent", "Older."),
        ("needs_look", "check", MARKUP),
    ];
    for (disposition, source, note) in advice {
        records.advise("whole", "", disposition, source, note).await;
    }
    records
        .advise("whole", "other basis", "accepted", "agent", "Stale.")
        .await;
    let choice = json!([[["take", first]], [["take", second]]]);
    records
        .item("choice", "single", &choice, json!({"frame_rate":"fast"}))
        .await;
    let long = "Long. ".repeat(700);
    records
        .advise("choice", "draft", "accepted", "agent", &long)
        .await;
    records
        .advise("choice", "", "needs_look", "agent", "Dismissed.")
        .await;
    records
        .advise(
            "choice",
            "",
            "excluded",
            "agent",
            "Not a choice of the page.",
        )
        .await;
    let twice = json!([[["take", first]], [["reference", first], ["take", second]]]);
    let both = json!([[
        ["reference", first],
        ["take", first],
        ["model_sheet", first]
    ]]);
    records.item("both", "list", &both, json!({})).await;
    let film = json!({"frame_rate":23.976_023_976_023_978});
    records.item("twice", "single", &twice, film).await;
    seed_edges(&records, [first, sheet]).await;
    [take, sheet, earlier, first, second]
}

/// The item whose take the named one shows. A successor's item shows one of its predecessor.
fn owner_of(name: &str) -> &str {
    match name {
        "kept" => "before",
        own => own,
    }
}

struct Records<'a> {
    f: &'a Fixture,
    project: &'a str,
}

impl Records<'_> {
    fn id(&self, kind: &str, name: &str) -> String {
        format!("{kind}-{name}-{}", self.project)
    }

    /// `parents` are the type, the round and the item. An empty one is null. The store keeps the body of
    /// a long record apart and only its index fields in the row. Here the note is what is long.
    async fn add(&self, family: &str, id: &str, parents: Option<[&str; 3]>, mut body: Value) {
        body["created_at"] = json!("2026-12-22T00:00:00Z");
        let [kind, round, item] = parents.unwrap_or_default();
        let long = body["note"].as_str().is_some_and(|note| note.len() > 4000);
        let payload = long.then(|| body.to_string());
        if long {
            body.as_object_mut().unwrap().remove("note");
        }
        sqlx::query(
            "WITH saved AS (INSERT INTO checklist.payloads(id,bytes,sha256,part_count)
                SELECT gen_random_uuid(),octet_length($8),sha256(convert_to($8,'UTF8')),1
                WHERE $8::text IS NOT NULL RETURNING id),
             part AS (INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
                SELECT id,0,convert_to($8,'UTF8') FROM saved RETURNING payload_id)
             INSERT INTO checklist.media_records(id,project_id,revision,family,type_id,round_id,item_id,
                state,details,payload_id)
             VALUES ($1,$2,1,$3,NULLIF($4,''),NULLIF($5,''),NULLIF($6,''),
                CASE $3 WHEN 'media_round' THEN 'draft' END,$7,(SELECT payload_id FROM part))",
        )
        .bind(id)
        .bind(self.project)
        .bind(family)
        .bind(kind)
        .bind(round)
        .bind(item)
        .bind(body)
        .bind(payload)
        .execute(&self.f.pool)
        .await
        .unwrap();
    }

    async fn file(&self, name: &str) -> Uuid {
        let id =
            objects::insert_object(self.f, "media", None, name, &Digest::hash(objects::BODY)).await;
        sqlx::query("UPDATE checklist.objects SET project_id=$2 WHERE id=$1")
            .bind(id)
            .bind(self.project)
            .execute(&self.f.pool)
            .await
            .unwrap();
        id
    }

    /// `candidates` holds the slot and the file of each candidate.
    async fn item(&self, name: &str, layout: &str, candidates: &Value, metadata: Value) {
        let (round, item) = (self.id("round", layout), self.id("item", name));
        let target = self.id("target", name);
        let owner = self.id("item", owner_of(name));
        let body = json!({"draft_target_id":target});
        self.add("media_item", &item, Some(["", &round, ""]), body)
            .await;
        let mut ids = Vec::new();
        for (at, slots) in candidates.as_array().unwrap().iter().enumerate() {
            let id = self.id("candidate", &format!("{name}-{at}"));
            self.candidate(&id, [&round, &owner, &target], slots).await;
            ids.push(id);
        }
        let body = json!({"title":format!("review {name}"),"candidate_ids":ids,"metadata":metadata,
            "type_revision_id":self.id("definition",layout),"publication_ready":true,
            "review_basis_signature":format!("basis {name}"),"published_from_target_id":format!("draft of {name}")});
        self.add(
            "media_item_target",
            &target,
            Some(["", &round, &item]),
            body,
        )
        .await;
    }

    /// `slots` holds the slot and the file of each one. `parents` are the round, the item and the target.
    async fn candidate(&self, id: &str, [round, item, target]: [&str; 3], slots: &Value) {
        let mut listed = Vec::new();
        for slot in slots.as_array().unwrap() {
            self.reference(target, slot[1].as_str().unwrap()).await;
            listed.push(json!({"slot_id":slot[0],"attachment_id":slot[1],"object_id":slot[1]}));
        }
        let body = json!({"slots":listed});
        self.add("media_candidate", id, Some(["", round, item]), body)
            .await;
    }

    async fn reference(&self, target: &str, object: &str) {
        sqlx::query(
            "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,active)
             VALUES ($1::uuid,'media_item_target',$2,'original',$3,true) ON CONFLICT DO NOTHING",
        )
        .bind(object)
        .bind(target)
        .bind(self.project)
        .execute(&self.f.pool)
        .await
        .unwrap();
    }

    /// `basis` is empty for the item's own basis and target, `draft` for the Draft that it was published from.
    async fn advise(&self, name: &str, basis: &str, disposition: &str, source: &str, note: &str) {
        let layout = if name == "whole" { "list" } else { "single" };
        let (round, item) = (self.id("round", layout), self.id("item", name));
        let (target, phase) = match basis {
            "draft" => (format!("draft of {name}"), "draft"),
            _ => (self.id("target", name), "published"),
        };
        let own = basis.is_empty() || basis == "draft";
        let basis = if own {
            format!("basis {name}")
        } else {
            basis.to_owned()
        };
        let id = Uuid::new_v4().to_string();
        let body = json!({"target_id":target,"target_phase":phase,"disposition":disposition,
            "review_basis_signature":basis,"source":source,"note":note});
        self.add("media_suggestion", &id, Some(["", &round, &item]), body)
            .await;
    }
}
