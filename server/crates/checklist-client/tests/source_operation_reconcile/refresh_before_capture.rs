//! CL-875: a login that is refreshed while no capture runs must reach the next capture.

use crate::harness::{
    FixtureIds, MockReply, agent_creds, applied_receipt, call_shared, capture_call, enroll_session,
    start_mock, ticket_reply,
};
use serde_json::json;
use std::time::Duration;

/// Serve `reply` to the refreshed token only: the server revoked every earlier token.
/// A ticket read gets the ticket, also after a refused upload.
fn refreshed_only(reply: MockReply, header: &str) -> MockReply {
    let (MockReply::Json(status, body), MockReply::Json(_, ticket)) = (reply, ticket_reply())
    else {
        unreachable!("the fixture replies are static");
    };
    let header = header.to_owned();
    MockReply::Check(Box::new(move |request| {
        if !request.headers.contains(&header) {
            let refusal = json!({"error": {"code": "NOT_AUTHORIZED"}});
            return ("401 Unauthorized", refusal);
        }
        let ticket_read = request.path.contains("/tickets/");
        (status, if ticket_read { ticket } else { body })
    }))
}

fn replies(ids: &FixtureIds, origin: &str) -> Vec<MockReply> {
    let (token, credentials) = agent_creds(16, 600);
    let header = format!("authorization: bearer {}\r\n", token.to_ascii_lowercase());
    let refresh = "POST /v1/auth/token/refresh";
    let capture = ids.capture_start().into_iter().chain([
        ids.published(),
        applied_receipt(ids.reg, "cap-refreshed", true),
        applied_receipt(ids.reg, "cap-refreshed", true),
    ]);
    ids.enroll_replies(origin, 2, 15)
        .into_iter()
        .chain([
            ids.challenge(origin, "token_refresh", refresh, "agent-1"),
            MockReply::Json("200 OK", credentials),
        ])
        .chain(capture.map(|reply| refreshed_only(reply, &header)))
        .collect()
}

/// Refresh the login before the first capture: at the start of a turn, or by the capture call.
async fn capture_after_refresh(at_turn_start: bool) {
    let ids = FixtureIds::new();
    let (origin, requests) = start_mock(|origin| replies(&ids, origin)).await;
    let (mut machine, mut session) = enroll_session(&origin, &ids, false, Vec::new()).await;
    if at_turn_start {
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        let mut verify = async |_| Ok(None);
        session.refresh_if_due(&machine, &mut verify).await.unwrap();
    }
    let budget = Duration::from_secs(5);
    let reply = call_shared(&mut machine, &mut session, capture_call(), budget).await;
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["command_outcome"], "succeeded", "{reply}");
    assert_eq!(data["data"]["capture_id"], "cap-refreshed", "{reply}");
    assert_eq!(requests.await.unwrap().len(), 12);
}

#[tokio::test]
async fn a_capture_uses_the_login_refreshed_at_the_start_of_the_turn() {
    capture_after_refresh(true).await;
}

#[tokio::test]
async fn a_capture_uses_the_login_that_its_own_call_refreshed() {
    capture_after_refresh(false).await;
}
