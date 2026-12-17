use super::*;

#[test]
fn mixed_choice_and_free_text_payload_preserves_options_labels_and_verbatim_text() {
    let form = json!({
        "title": "ME-132 image source",
        "questions": [
            {
                "id": "source",
                "type": "choice",
                "prompt": "Which image source should we use?",
                "options": [
                    {"id": "stock", "label": "Use stock art"},
                    {"id": "custom", "label": "Generate custom art"}
                ]
            },
            {"id": "notes", "type": "text", "prompt": "Additional art direction"}
        ],
        "file_requests": []
    });
    let answers = vec![
        json!({"question_id": "source", "option_ids": ["custom"], "custom_text": ""}),
        json!({"question_id": "notes", "text": "  Keep warm lantern light\nNo text overlay  "}),
    ];
    let (body, details) = continuation_payload(&ContinuationInput {
        ticket_key: "ME-132",
        request_id: "req-1",
        form_revision: 1,
        form: &form,
        response_id: "resp-1",
        action: "answered",
        complete: true,
        partial: false,
        explanation: "Prioritize readability on dark backgrounds.",
        answers: &answers,
        files: &[],
    });
    assert!(
        body.starts_with("Ticket metadata: ME-132. Human response saved for form 1: answered.")
    );
    assert!(body.contains("Selected: Generate custom art (custom)"));
    assert!(body.contains("Answer:   Keep warm lantern light\nNo text overlay  "));
    assert!(body.contains("Explanation: Prioritize readability on dark backgrounds."));
    assert_eq!(details["human_request_id"], "req-1");
    assert_eq!(details["human_response_id"], "resp-1");
    assert_eq!(details["form_revision"], 1);
    let hr = &details["human_response"];
    assert_eq!(
        hr["answers"][0]["selected_options"],
        json!([{"id": "custom", "label": "Generate custom art"}])
    );
    assert_eq!(hr["answers"][0]["options"], form["questions"][0]["options"]);
    assert_eq!(
        hr["answers"][1]["text"],
        "  Keep warm lantern light\nNo text overlay  "
    );
}

#[test]
fn multi_select_custom_check_and_files_render_verbatim() {
    let form = json!({
        "title": "Build checks",
        "questions": [
            {
                "id": "channels",
                "type": "choice",
                "multiple": true,
                "allow_custom": true,
                "prompt": "Pick channels",
                "options": [{"id": "alpha", "label": "Alpha"}, {"id": "beta", "label": "Beta"}]
            },
            {"id": "gate", "type": "check", "prompt": "Verified?"}
        ],
        "file_requests": [{"id": "log", "prompt": "Attach build log"}]
    });
    let answers = vec![
        json!({"question_id": "channels", "option_ids": ["alpha", "beta"], "custom_text": "canary-1"}),
        json!({"question_id": "gate", "result": "passed"}),
    ];
    let files = vec![json!({
        "file_request_id": "log",
        "object_refs": [{"object_id": "o1"}],
        "explanation": "Captured after retry"
    })];
    let (body, details) = continuation_payload(&ContinuationInput {
        ticket_key: "CL-709",
        request_id: "req-2",
        form_revision: 2,
        form: &form,
        response_id: "resp-2",
        action: "answered",
        complete: false,
        partial: true,
        explanation: "",
        answers: &answers,
        files: &files,
    });
    assert!(body.contains("Status: partial"));
    assert!(body.contains("Selected: Alpha (alpha), Beta (beta)"));
    assert!(body.contains("Custom answer: canary-1"));
    assert!(body.contains("Result: passed"));
    assert!(body.contains("Files: 1 selected"));
    assert!(body.contains("Explanation: Captured after retry"));
    assert_eq!(
        details["human_response"]["files"][0]["prompt"],
        "Attach build log"
    );
}

#[test]
fn agent_request_view_strips_owner_fields_and_resolves_form_history_options() {
    let mut detail = json!({
        "id": "req-3",
        "form_revision": 2,
        "owner_actions": ["answer", "cancel"],
        "owner_snoozed": true,
        "questions": [{
            "id": "q1",
            "type": "choice",
            "prompt": "Revised prompt",
            "options": [{"id": "opt_v2", "label": "Revised Option"}]
        }],
        "file_requests": [],
        "form_history": [{
            "form_revision": 1,
            "questions": [{
                "id": "q1",
                "type": "choice",
                "prompt": "Original prompt",
                "options": [{"id": "opt_v1", "label": "Original Option"}]
            }],
            "file_requests": []
        }],
        "responses": [
            {"id": "r1", "form_revision": 1, "answers": [{"question_id": "q1", "option_ids": ["opt_v1"], "custom_text": ""}]},
            {"id": "r2", "form_revision": 2, "answers": [{"question_id": "q1", "option_ids": ["opt_v2"], "custom_text": ""}]}
        ]
    });
    prepare_agent_request_view(&mut detail);
    assert!(detail.get("owner_actions").is_none());
    assert!(detail.get("owner_snoozed").is_none());
    assert_eq!(
        detail["responses"][0]["answers"][0]["prompt"],
        "Original prompt"
    );
    assert_eq!(
        detail["responses"][0]["answers"][0]["selected_options"],
        json!([{"id": "opt_v1", "label": "Original Option"}])
    );
    assert_eq!(
        detail["responses"][1]["answers"][0]["prompt"],
        "Revised prompt"
    );
    assert_eq!(
        detail["responses"][1]["answers"][0]["selected_options"],
        json!([{"id": "opt_v2", "label": "Revised Option"}])
    );
}
