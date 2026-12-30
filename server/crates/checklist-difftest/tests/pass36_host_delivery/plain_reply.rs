//! CL-737: a non-holder that received a direct ticket note replies with plain `reply_to`
//! (no repeated `recipient`) and reaches the sender, without gaining claim or write authority.

use super::env::{Agent, Env, TASK_ACTIVE, TASK_LATE};
use super::flow::{self, Sent};
use crate::suite_pass36_host_delivery::fixtures::PROJECT;
use serde_json::{Value, json};

const BODY: &str = "Please check the migration order.";

/// The direct note's recipient answers an expected reply with plain `reply_to`; everyone else
/// stays refused and the single reply allowance is consumed once.
#[checklist_test_pg::pg_test]
async fn direct_recipient_answers_expected_reply_with_plain_reply_to() {
    let env = Env::new().await;
    let sent = direct(&env, TASK_LATE, true).await;
    let plain = reply_args(TASK_LATE, &sent);
    let refused = [
        (&env.codex, plain.clone(), "FORBIDDEN"),
        (&env.claude, plain.clone(), "FORBIDDEN"),
        (&env.gemini, named(&plain, &env.claude), "FORBIDDEN"),
        (&env.gemini, reply_args(TASK_ACTIVE, &sent), "INVALID_INPUT"),
        (&env.gemini, other_project(&plain), "FORBIDDEN"),
    ];
    for (who, args, code) in refused {
        assert_eq!(env.err_code(who, "message_send", args).await, code);
    }
    assert_eq!(flow::outstanding(&env, &env.sender).await, 1);
    let answered = env.ok(&env.gemini, "message_send", plain.clone()).await;
    assert_eq!(
        copies(&answered),
        [(env.sender.id().to_owned(), "recipient")]
    );
    assert_eq!(answered["data"]["reply_to"], sent.message.as_str());
    assert_eq!(flow::outstanding(&env, &env.sender).await, 0);
    assert_eq!(
        env.err_code(&env.gemini, "message_send", plain).await,
        "FORBIDDEN",
        "the single reply allowance is spent"
    );
    no_ticket_authority(&env, &env.gemini).await;
}

/// Without `expects_reply`, the direct recipient's plain reply also returns to the sender,
/// alongside the current handlers; non-recipients and explicit audiences keep ticket routing.
#[checklist_test_pg::pg_test]
async fn plain_reply_to_direct_note_returns_to_sender_alongside_handlers() {
    let env = Env::new().await;
    let unheld = direct(&env, TASK_LATE, false).await;
    let plain = reply_args(TASK_LATE, &unheld);
    let other = env.ok(&env.codex, "message_send", plain.clone()).await;
    assert!(
        copies(&other).is_empty(),
        "a non-recipient reply is an ordinary ticket note"
    );
    assert_eq!(other["data"]["delivery_status"], "saved_for_pickup");
    let mut narrowed = plain.clone();
    narrowed["audience"] = json!("holder");
    let narrowed = env.ok(&env.gemini, "message_send", narrowed).await;
    assert!(
        copies(&narrowed).is_empty(),
        "an explicit audience keeps its fan-out"
    );
    let answered = env.ok(&env.gemini, "message_send", plain).await;
    assert_eq!(
        copies(&answered),
        [(env.sender.id().to_owned(), "recipient")]
    );

    env.claim(&env.claude, TASK_ACTIVE).await;
    let held = direct(&env, TASK_ACTIVE, false).await;
    let answered = env
        .ok(&env.gemini, "message_send", reply_args(TASK_ACTIVE, &held))
        .await;
    let mut expected = vec![
        (env.claude.id().to_owned(), "handler"),
        (env.sender.id().to_owned(), "recipient"),
    ];
    expected.sort();
    assert_eq!(copies(&answered), expected);
    no_ticket_authority(&env, &env.gemini).await;
}

async fn direct(env: &Env, task: &str, expects_reply: bool) -> Sent {
    let args = json!({"project_id":PROJECT,"task_id":task,"body":BODY,"expects_reply":expects_reply,
        "recipient":{"kind":"session","session_id":env.gemini.id()}});
    flow::send_one(env, &env.sender, &env.gemini, args).await
}

fn reply_args(task: &str, sent: &Sent) -> Value {
    json!({"project_id":PROJECT,"task_id":task,"reply_to":sent.message,"body":"Order checked."})
}

fn named(args: &Value, to: &Agent) -> Value {
    let mut args = args.clone();
    args["recipient"] = json!({"kind":"session","session_id":to.id()});
    args
}

fn other_project(args: &Value) -> Value {
    let mut args = args.clone();
    args["project_id"] = json!("00000000-0000-4000-8000-0000000c1737");
    args
}

/// Sorted `(recipient_session_id, recipient_role)` of the reply's deliveries.
fn copies(reply: &Value) -> Vec<(String, &str)> {
    let mut copies: Vec<_> = reply["data"]["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            let session = d["recipient_session_id"].as_str().unwrap().to_owned();
            (session, d["recipient_role"].as_str().unwrap())
        })
        .collect();
    copies.sort();
    copies
}

/// Replying grants no claim: the replier still holds no ticket afterwards.
async fn no_ticket_authority(env: &Env, who: &Agent) {
    let work = env.ok(who, "my_work", json!({"project_id":PROJECT})).await;
    assert_eq!(work["active_claims"], json!([]), "{work}");
}
