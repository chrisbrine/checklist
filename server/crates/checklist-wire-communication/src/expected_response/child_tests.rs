use super::*;

fn slots() -> Value {
    initial_expectation(
        ("sender", "agent"),
        ("tracked", false),
        Some("all_recipients".into()),
        vec![
            json!({"session_id":"h","role":"handler","state":"pending"}),
            json!({"session_id":"a","role":"registered_child","state":"pending"}),
            json!({"session_id":"b","role":"registered_child","state":"pending"}),
        ],
        "then",
    )
}

fn reply(exp: &mut Value, who: &str, role: &str, id: &str) {
    apply_response_transition(exp, false, Some(role), (id, who, None, "", "now"));
}

#[test]
fn each_child_and_the_holder_answer_only_their_own_slot() {
    for first in ["h", "a"] {
        let mut exp = slots();
        let role = if first == "h" {
            "handler"
        } else {
            "registered_child"
        };
        reply(&mut exp, first, role, "one");
        reply(&mut exp, first, role, "two");
        assert_eq!(exp["answered_count"], 1);
        assert!(!session_owes_reply(&exp, first, &[role]));
        assert!(session_owes_reply(&exp, "b", &["registered_child"]));
        reply(&mut exp, "other", "registered_child", "three");
        assert_eq!(exp["answered_count"], 1);
        reply(&mut exp, "b", "registered_child", "four");
        assert_eq!(exp["answered_count"], 2);
        reply(&mut exp, "h", "handler", "five");
        reply(&mut exp, "a", "registered_child", "six");
        assert_eq!(exp["state"], "answered");
    }
}

#[test]
fn only_a_separate_reply_can_settle_an_inherited_duty() {
    let mut exp = slots();
    reply(&mut exp, "a", "registered_child", "one");
    reply(&mut exp, "a", "handler", "one");
    assert_eq!(exp["answered_count"], 1);
    reply(&mut exp, "a", "handler", "two");
    assert_eq!(exp["answered_count"], 2);
    assert_eq!(exp["recipients"][0]["answered_by_session_id"], "a");
    assert!(!session_owes_reply(&exp, "a", &["handler"]));
}

#[test]
fn exact_session_questions_never_transfer_by_role() {
    let mut exp = slots();
    exp["responsible_role"] = Value::Null;
    exp["recipients"] = json!([exp["recipients"][0]]);
    exp["required_count"] = json!(1);
    reply(&mut exp, "other", "handler", "one");
    assert!(!session_owes_reply(&exp, "other", &["handler"]));
    assert_eq!(exp["answered_count"], 0);
    reply(&mut exp, "h", "handler", "two");
    assert_eq!(exp["state"], "answered");
}

#[test]
fn a_sender_slot_is_never_a_transferable_obligation() {
    let mut exp = slots();
    exp["sender_session_id"] = json!("h");
    assert!(!session_owes_reply(&exp, "new", &["handler"]));
    reply(&mut exp, "new", "handler", "one");
    assert_eq!(exp["answered_count"], 0);
}
