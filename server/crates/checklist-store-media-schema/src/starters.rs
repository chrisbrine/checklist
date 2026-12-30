use serde_json::{Value, json};

pub const STARTERS: &[(&str, &str)] = &[
    ("generic", "Text and images"),
    ("text", "Story text"),
    ("animation", "Character animation images"),
    ("video", "Video takes"),
    ("animation_video", "Animation takes"),
    ("audio", "Audio takes"),
];

pub fn starter_schema(starter: &str, title: &str) -> Value {
    let mut definition = json!({
        "schema_version": 1, "name": title,
        "slots": [
            {"id": "text", "kind": "text", "material": true},
            {"id": "image", "kind": "image", "material": true}
        ],
        "layout": {"kind": "generic"}
    });
    let directions = json!(["N", "NE", "E", "SE", "S", "SW", "W", "NW"]);
    match starter {
        "text" => {
            definition["slots"] = json!([{"id": "text", "kind": "text", "required": true}]);
            definition["layout"] = json!({"kind": "text_compare", "primary_slot_id": "text"});
        }
        "animation" => {
            definition["fields"] = json!([
                {"id": "character", "kind": "short_text", "material": true},
                {"id": "animation_label", "kind": "short_text", "material": true},
                {"id": "direction", "kind": "choice", "material": true, "choices": directions}
            ]);
            definition["layout"] = json!({"kind": "image_compare", "primary_slot_id": "image"});
        }
        "audio" | "video" => {
            definition["slots"] = json!([
                {"id": "take", "label": "Take", "kind": starter, "material": true},
                {"id": "reference", "label": "Reference", "kind": starter, "material": true}
            ]);
            definition["layout"] = json!({
                "kind": format!("{starter}_compare"), "primary_slot_id": "take",
                "reference_slot_id": "reference"
            });
        }
        "animation_video" => apply_animation_video(&mut definition, directions),
        _ => {}
    }
    definition
}

fn apply_animation_video(definition: &mut Value, directions: Value) {
    definition["fields"] = json!([
        {"id": "character", "label": "Character", "kind": "short_text", "required": true, "material": true},
        {"id": "animation_label", "label": "Action", "kind": "short_text", "required": true, "material": true},
        {"id": "direction", "label": "Direction", "kind": "choice", "required": true, "material": true, "choices": directions},
        {"id": "take", "label": "Take", "kind": "short_text", "material": true},
        {"id": "hint", "label": "Hint", "kind": "long_text", "material": false},
        {"id": "frame_rate", "label": "Frame rate (fps)", "kind": "number", "material": true}
    ]);
    definition["slots"] = json!([
        {"id": "take", "label": "Take", "kind": "video", "material": true},
        {"id": "model_sheet", "label": "Model sheet", "kind": "image", "material": true},
        {"id": "concept_art", "label": "Concept art", "kind": "image", "material": true},
        {"id": "reference", "label": "Earlier take", "kind": "video", "material": true}
    ]);
    definition["layout"] = json!({
        "kind": "video_compare", "primary_slot_id": "take",
        "reference_slot_ids": ["model_sheet", "concept_art", "reference"],
        "loop": true, "frame_rate_field_id": "frame_rate", "review_in_draft": true
    });
}
