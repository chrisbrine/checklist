//! The recovery of a media command that its round refuses.

use super::*;

/// CL-883: the advice is the step of the refusal, and the next read is the round itself, also for
/// the reply of `operation_wait`, whose arguments name no round.
#[test]
fn media_round_refusals_advise_their_own_step_and_read_the_round() {
    let step = "Create a new round with media_round_create.";
    let direct = json!({"project_id": "proj-1", "round_id": "round-1"});
    let waited =
        json!({"project_id": "proj-1", "operation_id": "11111111-1111-4111-8111-111111111111"});
    for (tool, args, code) in [
        ("media_decide", &direct, "MEDIA_ROUND_CLOSED"),
        ("media_suggest", &direct, "MEDIA_MANIFEST_CHANGED"),
        ("operation_wait", &waited, "MEDIA_ROUND_NO_SUCCESSOR"),
    ] {
        let details = json!({"round_id": "round-1", "state": "archived", "next_step": step});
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
        let recovery = &reply["structuredContent"]["recovery"];
        assert_eq!(
            recovery["retry"]["advice"],
            "The write did not apply. Create a new round with media_round_create. Omit command_id for the new command."
        );
        let read = &recovery["next_action"];
        assert_eq!(read["tool"], "media_round_get", "{tool} {code}");
        assert_eq!(
            read["arguments"],
            json!({"project_id": "proj-1", "round_id": "round-1"})
        );
        assert_eq!(reply["structuredContent"]["error"]["details"], details);
    }
}
