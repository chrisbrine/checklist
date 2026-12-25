//! CL-820: the broker marks the refusal of a call that waits for its proof, asks for the proof
//! before the channel's recheck, and rechecks the channel before it uses a late proof.

use super::*;
use checklist_client::commands::mcp::{
    channel::{stamp_deadline, write_frame},
    take_proof_mark,
};
use std::{cell::RefCell, sync::Arc, time::Duration};
use tokio::io::{BufReader, duplex};

/// A host whose call gets its proof at the look with number `proved`, from 1.
#[derive(Default)]
struct LateHost {
    proved: usize,
    refusal: Option<Refusal>,
    looks: std::cell::Cell<usize>,
    steps: RefCell<Vec<&'static str>>,
}

impl Host for LateHost {
    type Session = ();

    fn conversation(&self, _request: &Value) -> Result<ConversationTarget, Refusal> {
        self.steps.borrow_mut().push("look");
        self.looks.set(self.looks.get() + 1);
        if self.looks.get() == self.proved {
            return Ok(ConversationTarget::root(Uuid::from_u128(820)));
        }
        Err(self.refusal.unwrap_or(Refusal::ProofPending))
    }

    fn waits_for_proof(&self, _request: &Value) -> bool {
        self.refusal.is_none() && self.looks.get() > 0
    }

    async fn recheck(&self) -> Result<(), Refusal> {
        self.steps.borrow_mut().push("recheck");
        Ok(())
    }

    fn close(&self) {}

    fn stored_catalog(&self) -> Tools {
        Tools {
            shared: Arc::from([]),
            host: Vec::new(),
        }
    }

    fn git_capture_available(&self) -> bool {
        false
    }

    fn held_conversations(&self, _deadline: Instant) -> Option<BTreeSet<Uuid>> {
        None
    }

    fn can_release_checkout(&self, (): &mut ()) -> bool {
        true
    }

    async fn enroll(
        &mut self,
        _conversation: &ConversationTarget,
        _io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        _window: (&Value, Instant),
    ) -> io::Result<Enrollment<()>> {
        self.steps.borrow_mut().push("enroll");
        Ok(BeforeDispatch::Finished(Ok(((), self.stored_catalog()))))
    }

    async fn exchange(
        &mut self,
        (): &mut (),
        _io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        _deadline: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        self.steps.borrow_mut().push("send");
        let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{"structuredContent":{}}});
        Ok(Some((reply, Disposition::Continue)))
    }
}

/// Send the same call `count` times and return the replies.
async fn ask(host: &mut LateHost, count: usize) -> Vec<Value> {
    let (front, back) = duplex(64 * 1024);
    let client = async {
        let mut front = BufReader::new(front);
        let mut call =
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"task_create"}});
        stamp_deadline(&mut call, Instant::now() + Duration::from_secs(10)).unwrap();
        write_frame(&mut front, &json!({"origin":"o"}))
            .await
            .unwrap();
        read_value(&mut front).await.unwrap();
        let mut replies = Vec::new();
        for _ in 0..count {
            write_frame(&mut front, &call).await.unwrap();
            replies.push(read_value(&mut front).await.unwrap());
        }
        replies
    };
    let broker = async move {
        let (reader, mut writer) = tokio::io::split(back);
        serve(host, "o", &mut BufReader::new(reader), &mut writer).await
    };
    let (replies, served) = tokio::join!(client, broker);
    served.unwrap();
    replies
}

#[tokio::test]
async fn a_late_proof_is_used_only_after_a_recheck_of_the_channel() {
    let mut host = LateHost {
        proved: 3,
        ..LateHost::default()
    };
    let mut replies = ask(&mut host, 3).await;
    let marks: Vec<bool> = replies.iter_mut().map(take_proof_mark).collect();
    assert_eq!(marks, [true, true, false]);
    assert_eq!(replies[0]["result"]["isError"], true);
    assert!(replies[2]["result"].get("isError").is_none());
    let steps = [
        "recheck", "look", "look", "look", "recheck", "enroll", "send",
    ];
    assert_eq!(*host.steps.borrow(), steps);
}

/// Each refusal without a proof names its code, says that the call was not sent and gives a
/// next step. The structured advice agrees with it.
#[tokio::test]
async fn every_refusal_without_a_proof_says_what_happened_and_what_to_do() {
    for refusal in [
        Refusal::NoSessionId,
        Refusal::AmbiguousSession,
        Refusal::TranscriptLimit,
        Refusal::CodexThreadRequired,
        Refusal::CodexRolloutMissing,
        Refusal::CodexRolloutUnproven,
        Refusal::CodexWorkspaceMismatch,
        Refusal::UnknownProcess,
        Refusal::Unavailable,
    ] {
        let mut host = LateHost {
            refusal: Some(refusal),
            ..LateHost::default()
        };
        let mut reply = ask(&mut host, 1).await.remove(0);
        assert!(!take_proof_mark(&mut reply), "{reply}");
        let message = reply["result"]["content"][0]["text"].as_str().unwrap();
        let start = format!(
            "{}: Checklist did not send this call, because ",
            refusal.code()
        );
        assert!(message.starts_with(&start), "{message}");
        let next = message.contains(". Send it") || message.contains(". Start a");
        assert!(
            next || message.contains(". Send the same call"),
            "{message}"
        );
        let data = &reply["result"]["structuredContent"];
        assert_eq!(data["write_outcome"], "rejected_before_execution");
        assert_eq!(data["recovery"]["retry"]["retryable"], true);
    }
}
