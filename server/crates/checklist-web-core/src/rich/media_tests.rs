use super::*;
use serde_json::{Value, json};

const TYPES: &str = r#"{"project_id":"p"}"#;
const ROUND: &str = r#"{"project_id":"p","parent_id":"r"}"#;
const ITEM: &str = r#"{"project_id":"p","parent_id":"r","object_id":"i"}"#;

type Decoder = fn(&str, &str) -> Decoded;
/// A place in the reply and a value that is refused there.
type Fault = (&'static str, Value);

fn page_of(parent: Value, rows: Value) -> Value {
    json!({"schema_version":1,"project_id":"p","parent_id":parent,"rows":rows,"has_more":false,"next_cursor":null})
}

fn body(data: &Value) -> String {
    json!({ "data": data }).to_string()
}

fn detail(item: &Value) -> Value {
    json!({"schema_version":1,"item":item})
}

/// The reply passes as it is, and each single change makes the decoder refuse it whole.
fn refuses(decode: Decoder, scope: &str, valid: &Value, faults: Vec<Fault>) {
    if let Err(error) = decode(&body(valid), scope) {
        panic!("the valid reply is refused: {error:?}");
    }
    for (path, value) in faults {
        let mut changed = valid.clone();
        *changed
            .pointer_mut(path)
            .unwrap_or_else(|| panic!("{path}")) = value.clone();
        assert!(decode(&body(&changed), scope).is_err(), "{path} = {value}");
    }
}

fn round() -> Value {
    json!({"id":"r","project_id":"p","revision":"4","type_id":"t","type_title":"Takes","type_retired":false,
        "title":"é".repeat(512),"state":"open","item_count":"6","waiting_count":"4",
        "task":{"id":"task","key":"LAN-1","title":"Ticket","status_name":"Ready"},"created_at":"2026-12-25T10:00:00Z"})
}

fn header() -> Value {
    json!({"summary":round(),
        "layout":{"kind":"video_compare","loops":true,"review_in_draft":false,"frame_rate":null,
            "frame_rate_field_id":"frame_rate","primary_slot_id":"take","reference_slot_ids":["earlier"]},
        "fields":[{"id":"frame_rate","label":"Rate","kind":"number","choices":[]}],
        "slots":[{"id":"take","label":"Take","kind":"video"},{"id":"earlier","label":"Earlier take","kind":"video"}],
        "rubric":"Look at the hands.","direction_count":"1",
        "directions":[{"id":"d","kind":"direction","text":"Softer light","truncated":false,"created_at":"2026-12-25T10:00:00Z"}],
        "more_directions":null,"context_changed":false,"cancel_reason":null,"predecessor_round_id":null,
        "result":{"sent_at":null,"ticket_count":"0","tickets":[],"more_tickets":null,"unsent":"0","without_ticket":"0"}})
}

fn original(id: &str, candidate: Value) -> Value {
    json!({"reference_id":id,"version":"1","sha256":"a".repeat(64),"filename":format!("{id}.png"),"size":"9",
        "candidate":candidate,"reference":null,"take":true})
}

fn suggestion(id: &str, disposition: &str, candidate: Value) -> Value {
    json!({"id":id,"disposition":disposition,"note":"Because","source":"agent","candidate":candidate,"author":"Painter"})
}

fn item(id: &str) -> Value {
    json!({"id":id,"project_id":"p","round_id":"r","revision":"9007199254740993","target_id":"target","title":"Brazier",
        "order":"1","disposition":"pending","published":true,"ready":true,
        "metadata":[{"field_id":"direction","value":"SE"},{"field_id":"frame_rate","value":8.0},{"field_id":"done","value":true}],
        "group_path":[{"field_id":"character","value":"Bram","item_count":"7"}],"hint":"Hands","task":null,
        "review":{"round_title":"Round","candidates":2,"frame_rate":8.0,"suggestion":suggestion("s1", "accepted", json!(2))},
        "advice_count":2,"advised_candidates":[2,1],"originals":[original("a", json!(1)), original("b", json!(2))],
        "missing":[{"candidate":1,"label":"Take","take":true,"reason":"missing"}],
        "texts":[{"candidate":null,"reference":null,"label":"Line","text":"Hello","truncated":false,"size":"5"}],
        "decision":{"disposition":"accepted","note":"","candidate":1,"decided_at":"2026-12-24T10:00:00Z","current":false},
        "storage_order":17,"object_key":"private"})
}

fn counts(total: &str, pending: &str) -> Value {
    json!({"total":total,"shown":"1","pending":pending,"accepted":"0","changes_requested":"0","needs_look":"0","stale":"0","excluded":"0"})
}

fn items(rows: Value) -> Value {
    let mut page = page_of(json!("r"), rows);
    page["counts"] = counts("2", "2");
    page["marks"] = json!([{"id":"i","title":"Brazier","disposition":"pending"},{"id":"j","title":"Lantern","disposition":"pending"}]);
    page
}

fn advice(id: &str, second: u32, state: &str, suggested: Value) -> Value {
    json!({"id":id,"suggestion":suggested,"created_at":format!("2026-12-25T10:00:{second:02}.5Z"),"state":state})
}

fn item_detail() -> Value {
    detail(
        &json!({"summary":item("i"),"follow_up":{"kind":"ticket","task":null,"reason":null},"advice":[
        advice("s1", 9, "current", suggestion("s1", "accepted", json!(2))),
        advice("s2", 8, "current", suggestion("s2", "excluded", Value::Null)),
        advice("s3", 7, "outdated", suggestion("s3", "accepted", json!(5)))]}),
    )
}

fn example(id: &str) -> Value {
    json!({"id":id,"project_id":"p","round_id":"older","item_id":"i","target_id":"target","title":"Lamp","round_title":"Lamps",
        "source_name":"agent","decided_at":"2026-12-12T10:00:00Z","originals":[original("a", Value::Null)],"texts":[]})
}

#[test]
fn types_and_rounds_hold_their_rules() {
    let kind = json!({"id":"t","project_id":"p","revision":"1","title":"Takes","state":"adopted","enabled":true});
    let types = page_of(Value::Null, json!([kind]));
    let faults = vec![
        ("/rows/0/state", json!("retired")), // Turned on.
        ("/rows/0/state", json!("other")),
        ("/rows/0/revision", json!("0")),
        ("/rows/0/project_id", json!("q")),
        ("/rows/0/title", json!("x".repeat(513))),
        ("/schema_version", json!(2)),
    ];
    refuses(decode_media_types, TYPES, &types, faults);
    let rounds = page_of(Value::Null, json!([round()]));
    let faults = vec![
        ("/rows/0/waiting_count", json!("7")),
        ("/rows/0/state", json!("closed")), // Nothing waits in a closed round.
        ("/rows/0/state", json!("deleting")),
        ("/rows/0/item_count", json!(6)),
        ("/rows/0/task/id", json!("")),
        ("/parent_id", json!("r")),
    ];
    refuses(decode_media_rounds, TYPES, &rounds, faults);
}

#[test]
fn a_round_header_belongs_to_the_asked_round_and_names_only_its_own_slots() {
    let faults = vec![
        ("/item/summary/id", json!("other")),
        ("/item/layout/primary_slot_id", json!("gone")),
        ("/item/layout/reference_slot_ids", json!(["gone"])),
        ("/item/layout/frame_rate", json!(241)),
        ("/item/layout/kind", json!("page")),
        ("/item/slots/1/id", json!("take")),
        ("/item/rubric", json!("x".repeat(16_001))),
        ("/item/directions/0/kind", json!("owner")),
        ("/item/direction_count", json!("2")), // One of two, and no cursor to the other.
        ("/item/cancel_reason", json!("No longer needed")),
        ("/item/result/unsent", json!("-1")),
    ];
    refuses(decode_media_round, ROUND, &detail(&header()), faults);
}

#[test]
fn a_receipt_with_51_tickets_comes_in_two_parts() {
    let tickets = |range: std::ops::Range<u32>| -> Vec<Value> {
        range
            .map(|n| json!({"id":format!("t{n}"),"key":format!("LAN-{n}"),"title":null,"status_name":null}))
            .collect()
    };
    let mut first = detail(&header());
    first["item"]["summary"]["state"] = json!("closed");
    first["item"]["summary"]["waiting_count"] = json!("0");
    first["item"]["result"] = json!({"sent_at":"2026-12-24T10:00:00Z","ticket_count":"51","tickets":tickets(0..50),
        "more_tickets":"next","unsent":"0","without_ticket":"0"});
    let faults = vec![
        ("/item/result/more_tickets", Value::Null), // 51 are announced.
        ("/item/result/more_tickets", json!("not a cursor")),
        ("/item/result/sent_at", Value::Null),
        ("/item/result/ticket_count", json!("49")),
        ("/item/result/tickets", json!(tickets(0..51))),
        ("/item/result/tickets/1/id", json!("t0")),
    ];
    refuses(decode_media_round, ROUND, &first, faults);
    let mut second = first.clone();
    second["item"]["result"]["tickets"] = json!(tickets(50..51));
    second["item"]["result"]["more_tickets"] = Value::Null;
    assert!(decode_media_round(&body(&second), ROUND).is_err());
    let part = |name: &str| json!({"project_id":"p","parent_id":"r","part":name}).to_string();
    assert!(decode_media_round(&body(&second), &part("tickets")).is_ok());
    assert!(decode_media_round(&body(&second), &part("directions")).is_err());
    assert!(decode_media_round(&body(&second), &part("items")).is_err());
}

#[test]
fn items_keep_exact_revisions_and_drop_unknown_fields() {
    let valid = items(json!([item("i"), item("j")]));
    let text = decode_media_items(&body(&valid), ROUND).unwrap();
    assert!(
        text.contains("\"9007199254740993\"")
            && !text.contains("private")
            && !text.contains("storage_order")
    );
    let markup = "<img src=x onerror=alert(1)>";
    let mut hostile = valid.clone();
    hostile["rows"][0]["hint"] = json!(markup);
    let read: Value =
        serde_json::from_str(&decode_media_items(&body(&hostile), ROUND).unwrap()).unwrap();
    assert_eq!(read["rows"][0]["hint"], markup, "text stays text");
    let faults = vec![
        ("/rows/0/round_id", json!("other")),
        ("/rows/1/id", json!("i")),
        ("/rows/0/disposition", json!("approved")),
        ("/rows/0/target_id", Value::Null), // Published.
        ("/rows/0/advice_count", json!(0)),
        ("/rows/0/advice_count", json!(101)),
        ("/rows/0/advised_candidates", json!([1, 1])),
        ("/rows/0/advised_candidates", json!([3])),
        ("/rows/0/review/candidates", json!(9)),
        ("/rows/0/review/suggestion/candidate", Value::Null), // Which of the two?
        ("/rows/0/review/suggestion/id", Value::Null),
        ("/rows/0/review/suggestion/disposition", json!("needs_look")), // A flag names no candidate.
        ("/rows/0/originals/0/sha256", json!("A".repeat(64))),
        ("/rows/0/originals/0/candidate", json!(3)),
        ("/rows/0/missing/0/reason", json!("lost")),
        ("/rows/0/texts/0/text", json!("x".repeat(2_049))),
        ("/rows/0/decision/current", json!(true)), // Accepted, while the item waits.
        ("/rows/0/metadata/1/field_id", json!("direction")),
    ];
    refuses(decode_media_items, ROUND, &valid, faults);
}

#[test]
fn counts_add_up_and_the_ribbon_has_every_item_or_none() {
    let valid = items(json!([item("i"), item("j")]));
    let faults = vec![
        ("/counts/total", json!("3")),
        ("/counts/shown", json!("3")),
        ("/counts/pending", json!("18446744073709551615")),
        (
            "/marks",
            json!([{"id":"i","title":"Brazier","disposition":"pending"}]),
        ),
    ];
    refuses(decode_media_items, ROUND, &valid, faults);
    let mut none = valid;
    none["marks"] = json!([]);
    assert!(decode_media_items(&body(&none), ROUND).is_ok());
    let asked = detail(
        &json!({"project_id":"p","round_id":"r","counts":counts("2", "2"),"item":{"id":"i","shown":false}}),
    );
    let faults = vec![
        ("/item/round_id", json!("other")),
        ("/item/item", Value::Null),
        ("/item/item/id", json!("j")),
    ];
    refuses(decode_media_counts, ITEM, &asked, faults);
    assert!(
        decode_media_counts(&body(&asked), ROUND).is_err(),
        "nobody asked for an item"
    );
}

#[test]
fn an_item_lists_several_current_suggestions_and_agrees_with_its_row() {
    let faults = vec![
        ("/item/summary/id", json!("j")),
        ("/item/summary/advice_count", json!(1)),
        ("/item/advice/0/state", json!("dismissed")),
        ("/item/advice/1/id", json!("s1")),
        ("/item/advice/1/created_at", json!("2026-12-25T10:00:10Z")), // Newer than the first.
        ("/item/advice/2/state", json!("current")),                   // It names candidate 5 of 2.
        ("/item/follow_up/kind", json!("note")),
    ];
    refuses(decode_media_item, ITEM, &item_detail(), faults);
    let mut long = item_detail();
    long["item"]["summary"]["texts"][0]["text"] = json!("x".repeat(100_000));
    assert!(
        decode_media_item(&body(&long), ITEM).is_ok(),
        "one item has its texts whole"
    );
}

#[test]
fn a_hundred_current_suggestions_with_the_same_choice_are_valid() {
    let mut full = item_detail();
    let rows: Vec<Value> = (0..100)
        .map(|n| {
            let id = format!("s{n}");
            json!({"id":id,"suggestion":suggestion(&id, "accepted", json!(1)),"created_at":"2026-12-25T10:00:00Z","state":"current"})
        })
        .collect();
    full["item"]["advice"] = json!(rows);
    full["item"]["summary"]["advice_count"] = json!(100);
    full["item"]["summary"]["review"]["suggestion"] = suggestion("s0", "accepted", json!(1));
    assert!(decode_media_item(&body(&full), ITEM).is_ok());
}

#[test]
fn a_page_of_examples_can_be_empty_and_still_lead_on() {
    let valid = page_of(json!("r"), json!([example("e1"), example("e2")]));
    let faults = vec![
        ("/rows/0/round_id", json!("r")), // The asked round is no past round.
        ("/rows/0/originals", json!([])),
        ("/rows/1/id", json!("e1")),
        ("/has_more", json!(true)),
        ("/parent_id", json!("other")),
    ];
    refuses(decode_media_examples, ITEM, &valid, faults);
    let mut empty = page_of(json!("r"), json!([]));
    empty["has_more"] = json!(true);
    empty["next_cursor"] = json!("place-9");
    assert!(decode_media_examples(&body(&empty), ITEM).is_ok());
    assert!(decode_media_items(&body(&empty), ROUND).is_err());
    let nine: Vec<Value> = (0..9).map(|n| example(&format!("e{n}"))).collect();
    assert!(decode_media_examples(&body(&page_of(json!("r"), json!(nine))), ITEM).is_err());
}

#[test]
fn a_change_of_the_media_class_is_known() {
    let change = json!({"project_id":"p","projection":"media"}).to_string();
    assert!(decode_change(&change, TYPES).is_ok());
}
