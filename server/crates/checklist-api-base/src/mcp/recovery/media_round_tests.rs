//! The recovery of a media command that its round refuses.

use super::*;

/// The reply of `tool` after a refusal with this code and these details.
fn refused(tool: &str, args: &Value, code: &str, details: &Value) -> Value {
    let mut reply = json!({"isError": true, "structuredContent": {
        "command_id": "22222222-2222-4222-8222-222222222222",
        "command_outcome": "rejected",
        "error": {"code": code, "details": details}
    }});
    let hint = CallHint {
        tool,
        read_only: tool == "operation_wait",
        args,
    };
    let spec = OutcomeSpec {
        code: code.into(),
        write_outcome: json!("terminal_failure"),
        retryable: false,
        intent_policy: json!("new_intent_after_change"),
    };
    decorate_tool_reply(&mut reply, &hint, spec);
    reply
}

/// CL-883: the advice is the step of the refusal, and the next read is the round itself, also for
/// the reply of `operation_wait`, whose arguments name no round. Without a step it asks for nothing.
#[test]
fn media_round_refusals_advise_their_own_step_and_read_the_round() {
    let step = "Create a new round with media_round_create.";
    let told = "The write did not apply. Create a new round with media_round_create. Omit command_id for the new command.";
    let nothing = "The write did not apply, and nothing is left to do: the round is archived. Do not send this command again.";
    let direct = json!({"project_id": "proj-1", "round_id": "round-1"});
    let waited =
        json!({"project_id": "proj-1", "operation_id": "11111111-1111-4111-8111-111111111111"});
    let step = json!(step);
    for (tool, args, code, step, advice) in [
        ("media_decide", &direct, "MEDIA_ROUND_CLOSED", &step, told),
        (
            "media_suggest",
            &direct,
            "MEDIA_MANIFEST_CHANGED",
            &step,
            told,
        ),
        (
            "operation_wait",
            &waited,
            "MEDIA_ROUND_NO_SUCCESSOR",
            &step,
            told,
        ),
        (
            "media_round_finish",
            &direct,
            "MEDIA_ROUND_CLOSED",
            &Value::Null,
            nothing,
        ),
        (
            "operation_wait",
            &waited,
            "MEDIA_ROUND_CLOSED",
            &Value::Null,
            nothing,
        ),
    ] {
        let mut details = json!({"state": "archived", "next_step": step});
        if tool == "operation_wait" {
            details["round_id"] = json!("round-1");
        }
        let reply = refused(tool, args, code, &details);
        let recovery = &reply["structuredContent"]["recovery"];
        assert_eq!(recovery["retry"]["advice"], advice, "{tool} {code}");
        let read = &recovery["next_action"];
        assert_eq!(read["tool"], "media_round_get", "{tool} {code}");
        assert_eq!(
            read["arguments"],
            json!({"project_id": "proj-1", "round_id": "round-1"})
        );
        assert_eq!(reply["structuredContent"]["error"]["details"], details);
    }
}

/// A direct command that names only its item or its intake gets the read that it can still name.
#[test]
fn a_refusal_without_a_round_id_names_another_read() {
    let details = json!({"state": "closed", "next_step": Value::Null});
    for (tool, named, next) in [
        ("media_item_update", "item_id", "media_round_list"),
        ("media_intake_revise", "intake_id", "media_intake_get"),
    ] {
        let args = json!({"project_id": "proj-1", named: "named-1"});
        let reply = refused(tool, &args, "MEDIA_ROUND_CLOSED", &details);
        let read = &reply["structuredContent"]["recovery"]["next_action"];
        assert_eq!(read["tool"], next, "{tool}: {read}");
    }
}
