use super::display;
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn render(input: Value) -> Value {
    serde_json::from_str(&display(&input.to_string()).unwrap()).unwrap()
}

fn shared() -> Value {
    serde_json::from_str(include_str!(
        "../../../../../apps/macos/Tests/Shared/take-pieces.json"
    ))
    .unwrap()
}

// Match the server projection: identity keeps its first place and candidate,
// the final use determines the reference slot, any primary use sets take.
fn project(shared: &Value, case: &Value) -> Value {
    let own = case.get("own").unwrap_or(&shared["own"]).as_str();
    let files = case["files"].as_array().unwrap();
    let slots = shared["slots"].as_array().unwrap();
    let mut seen = BTreeSet::new();
    let mut originals = Vec::new();
    for first in files {
        let name = first["name"].as_str().unwrap();
        if !seen.insert(name) {
            continue;
        }
        let uses: Vec<_> = files.iter().filter(|file| file["name"] == name).collect();
        let last = uses.last().unwrap();
        let reference = slots
            .iter()
            .position(|s| s["id"] == last["slot"])
            .map(|at| json!({"place":at+1,"label":slots[at]["label"]}));
        originals.push(json!({
            "filename":name, "candidate":first["candidate"], "reference":reference,
            "take":own.map(|id| uses.iter().any(|file| file["slot"] == id))
        }));
    }
    json!({"originals":originals,"review":{}})
}

fn compare(row: &Value, output: &Value) -> Value {
    let files = &row["originals"];
    let pieces = |key: &str| {
        output[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| expected_piece(files, p))
            .collect::<Vec<_>>()
    };
    let rest: Vec<_> = output["rest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|at| &files[at.as_u64().unwrap() as usize]["filename"])
        .collect();
    json!({"main":pieces("main"),"others":pieces("others"),"rest":rest})
}

#[test]
fn shared_take_pieces_24_of_24() {
    let fixture = shared();
    let cases = fixture["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 24);
    for case in cases {
        let row = project(&fixture, case);
        let expected = json!({"main":case["main"],"others":case["others"],"rest":case["rest"]});
        assert_eq!(
            compare(&row, &render(row.clone())),
            expected,
            "{}",
            case["name"]
        );
    }
}

#[test]
fn still_names_are_all_or_none_and_unique_by_case() {
    let names = |a: &str, b: &str, count: usize| {
        let out = render(json!({"review":{"candidates": count},"originals":[
            {"filename":a,"candidate":1},{"filename":b,"candidate":2}
        ]}));
        json!([out["main"][0]["label"], out["main"][1]["label"]])
    };
    assert_eq!(
        names("Rote Bälle.jpg", "Old master oils.png", 2),
        json!(["Old master oils", "Rote Bälle"])
    );
    for other in [
        "same Look.jpg",
        "painted.png",
        "Look 2.png",
        "a_b c.png",
        "Two words.mp4",
        "Extra long name with more than forty letters.webp",
    ] {
        assert_eq!(
            names("Same look.png", other, 2),
            json!(["Candidate 1", "Candidate 2"])
        );
    }
    assert_eq!(
        names("Blue sky.jpg", "Old master oils.png", 3),
        json!(["Candidate 1", "Candidate 2"])
    );
}

#[test]
fn an_only_candidate_is_a_take_and_never_candidate_one() {
    let labels = |count: Value, earlier: bool, name: &str| {
        let mut files = vec![json!({"filename":name,"candidate":1,"take":true})];
        if earlier {
            files.push(
                json!({"filename":"earlier.mp4","reference":{"place":1,"label":"Earlier take"}}),
            );
        }
        let out = render(json!({"review":{"candidates":count},"originals":files}));
        out["main"]
            .as_array()
            .unwrap()
            .iter()
            .map(|piece| piece["label"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    for count in [json!(1), Value::Null] {
        for name in ["Sunrise.mp4", "Painted theater.png"] {
            assert_eq!(labels(count.clone(), false, name), ["Take"]);
            assert_eq!(
                labels(count.clone(), true, name),
                ["New take", "Earlier take"]
            );
        }
    }
}

#[test]
fn labels_and_rate_precedence() {
    let mut row = json!({"layout":{"frame_rate_field_id":"fps","frame_rate":12},"native_rate":30,
        "metadata":{"character":"_blue__fox ","animation_label":"slow_walk","direction":"n-e","take":2,
        "frame_rate":60,"fps":"23.976"}});
    let out = render(row.clone());
    assert_eq!(out["label"], "Blue fox · Slow walk · North-east · Take 2");
    assert_eq!(out["frame_rate"], 23.976);
    row["metadata"]["fps"] = json!(241);
    assert_eq!(render(row.clone())["frame_rate"], 12.0);
    row["layout"] = json!({});
    assert_eq!(render(row.clone())["frame_rate"], 60.0);
    row["metadata"] = json!({"take":"take_5"});
    let out = render(row.clone());
    assert_eq!(out["frame_rate"], 30.0);
    assert_eq!(
        out["label"],
        "Character not set · Action not set · Direction not set · Take 5"
    );
    row["metadata"] = json!({});
    row["title"] = json!("Original");
    row["native_rate"] = json!(300);
    let out = render(row);
    assert_eq!(out["label"], "Original");
    assert_eq!(out["frame_rate"], 240.0);
    assert_eq!(render(json!({"native_rate":0.5}))["frame_rate"], 1.0);
    assert_eq!(
        render(json!({"review":{"frame_rate":8}}))["frame_rate"],
        8.0
    );
    assert!(render(json!({}))["frame_rate"].is_null());
}

#[test]
fn refusals_preserve_both_places_and_adapter_capabilities() {
    let mut row = json!({"review":{},"originals":[{"filename":"old.MOV","reference":{"place":1,"label":"Earlier"}}]});
    let out = render(row.clone());
    assert_eq!(
        out["main"][0]["reason"],
        "This item came without a separate file of the new take."
    );
    assert!(
        out["main"][1]["reason"]
            .as_str()
            .unwrap()
            .starts_with("This browser does not show")
    );
    row["originals"][0]["host_supported"] = json!(true);
    row["originals"]
        .as_array_mut()
        .unwrap()
        .push(json!({"filename":"new.mp4","take":true,"failure":"transfer"}));
    let out = render(row);
    assert_eq!(
        out["main"][0]["reason"],
        "The server did not send this take."
    );
    assert!(out["main"][1]["reason"].is_null());
    for (failure, expected) in [
        ("decode", "cannot decode"),
        ("interrupted", "broke off"),
        ("unsupported", "cannot play"),
        ("autoplay", "Press Play"),
    ] {
        let out = render(json!({"originals":[{"filename":"new.mp4","failure":failure}]}));
        assert!(
            out["main"][0]["reason"]
                .as_str()
                .unwrap()
                .contains(expected)
        );
    }
}

#[test]
fn legacy_rows_and_stable_reference_ties() {
    let files = json!([{"filename":"sheet.jpg"},{"filename":"a.mp4"},{"filename":"b.mp4"},{"filename":"sound.wav"}]);
    let out = render(json!({"originals":files}));
    assert_eq!(
        compare(&json!({"originals":files}), &out),
        json!({
            "main":[["a.mp4","a.mp4"],["b.mp4","b.mp4"],["sound.wav","sound.wav","no picture"]],
            "others":[["sheet.jpg","sheet.jpg"]],"rest":[]
        })
    );
    let out = render(json!({"review":{},"originals":[
        {"filename":"z.png","candidate":2,"reference":{"place":1,"label":"First"}},
        {"filename":"a.png","candidate":1,"reference":{"place":1,"label":"Second"}}
    ]}));
    assert_eq!(out["main"][1]["index"], 0);
    assert_eq!(out["others"][0]["index"], 1);
}

#[test]
fn deliberate_faults_fail_the_display_contract() {
    let fixture = shared();
    let case = &fixture["cases"][3];
    let mut row = project(&fixture, case);
    row["metadata"] = json!({"frame_rate":12,"direction":"W"});
    let output = render(row.clone());
    let passes = |out: &Value| {
        compare(&row, out)["main"] == case["main"]
            && out["frame_rate"] == 12.0
            && out["label"] == "Character not set · Action not set · West · Take not set"
    };
    assert!(passes(&output));
    let mut reversed = output.clone();
    reversed["main"].as_array_mut().unwrap().reverse();
    assert!(!passes(&reversed));
    for (key, value) in [("frame_rate", json!(24)), ("label", json!("Wrong"))] {
        let mut bad = output.clone();
        bad[key] = value;
        assert!(!passes(&bad));
    }
}

fn expected_piece(files: &Value, p: &Value) -> Value {
    let label = &p["label"];
    let Some(index) = p["index"].as_u64() else {
        return json!([label, null, "no file"]);
    };
    let name = &files[index as usize]["filename"];
    if p["reason"].is_null() {
        json!([label, name])
    } else {
        json!([label, name, "no picture"])
    }
}

#[test]
fn runtime_failures_never_rearrange_a_card() {
    for review in [json!({}), Value::Null] {
        let mut row = json!({"review":review,"originals":[
            {"filename":"first.mp4"}, {"filename":"second.mp4"}, {"filename":"third.png"}, {"filename":"sound.wav"}
        ]});
        let expected = render(row.clone());
        for failure in [
            "autoplay",
            "interrupted",
            "decode",
            "transfer",
            "unsupported",
        ] {
            row["originals"][0]["failure"] = json!(failure);
            let mut actual = render(row.clone());
            assert!(actual["main"][0]["reason"].is_string());
            actual["main"][0]["reason"] = Value::Null;
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn host_support_does_not_make_a_sound_a_picture() {
    let row = json!({"review":{},"originals":[
        {"filename":"sound.wav","host_supported":true,"take":true}
    ]});
    let output = render(row);
    assert!(output["main"][0]["kind"].is_null());
    assert_eq!(
        output["main"][0]["reason"],
        "A sound has no picture. Open the details to listen to it."
    );
}
