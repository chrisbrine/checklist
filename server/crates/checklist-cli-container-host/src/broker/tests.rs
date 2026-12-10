use super::*;
use checklist_client::commands::mcp::channel::{stamp_deadline, write_frame};
use std::{cell::RefCell, collections::VecDeque, time::Duration};
use tokio::io::{BufReader, DuplexStream, duplex};

const ORIGIN: &str = "https://checklist.example.test";
const A: &str = "11111111-2222-4333-8444-555555555555";
const B: &str = "66666666-7777-4888-8999-aaaaaaaaaaaa";

#[derive(Default)]
struct Fake {
    refuse: bool,
    hide_catalog: bool,
    cancel_enroll: bool,
    fail_enroll: bool,
    revoke_exchange: bool,
    git: bool,
    ro: bool,
    stored: Vec<Value>,
    inventories: RefCell<VecDeque<BTreeSet<Uuid>>>,
    replay: BTreeSet<Uuid>,
    enrolls: Vec<Uuid>,
    revoked: Vec<Uuid>,
    exchanges: usize,
}

impl Host for Fake {
    type Session = Uuid;

    fn conversation(&self, request: &Value) -> Result<Uuid, Refusal> {
        request["params"]["_meta"]["conversation"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or(Refusal::NoSessionId)
    }

    fn recheck(&self) -> Result<(), Refusal> {
        if self.refuse {
            Err(Refusal::ExtraHolder)
        } else {
            Ok(())
        }
    }

    fn discovery_current(&self) -> bool {
        !self.hide_catalog
    }

    fn stored_catalog(&self) -> Vec<Value> {
        self.stored.clone()
    }

    fn git_capture_available(&self) -> bool {
        self.git
    }

    fn read_only(&self) -> bool {
        self.ro
    }

    fn held_conversations(&self, _deadline: Instant) -> Option<BTreeSet<Uuid>> {
        self.inventories.borrow_mut().pop_front()
    }

    fn can_release_checkout(&self, session: &mut Uuid) -> bool {
        !self.replay.contains(session)
    }

    async fn enroll(
        &mut self,
        conversation: Uuid,
        _io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        _window: (&Value, Instant),
    ) -> io::Result<Enrollment<Uuid>> {
        if self.cancel_enroll {
            return Ok(BeforeDispatch::Cancelled);
        }
        self.enrolls.push(conversation);
        if self.fail_enroll {
            return Ok(BeforeDispatch::Finished(Err(Box::new("test_enrollment"))));
        }
        let mut tools = vec![
            json!({"name":"ticket_get","annotations":{"readOnlyHint":true}}),
            json!({"name":"task_create","annotations":{"readOnlyHint":false}}),
        ];
        tools.extend(
            self.stored
                .iter()
                .filter(|tool| tool["name"] == "work_source_capture")
                .cloned(),
        );
        Ok(BeforeDispatch::Finished(Ok((conversation, tools))))
    }

    async fn exchange(
        &mut self,
        session: &mut Uuid,
        _io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        _deadline: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        self.exchanges += 1;
        let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{"conversation":session}});
        let disposition = if self.revoke_exchange {
            Disposition::Revoked
        } else {
            Disposition::Continue
        };
        Ok(Some((reply, disposition)))
    }

    fn revoke(&mut self, session: &mut Uuid) {
        self.revoked.push(*session);
    }
}

#[tokio::test]
async fn revoked_exchange_notifies_host_before_dropping_session() {
    let mut host = Fake {
        revoke_exchange: true,
        ..Fake::default()
    };
    let replies = drive(&mut host, vec![request(1, "tools/call", Some(A))]).await;
    assert_eq!(replies.len(), 1);
    assert_eq!(host.revoked, vec![Uuid::parse_str(A).unwrap()]);
}

#[tokio::test]
async fn cancelled_enrollment_cannot_exchange_and_unbound_discovery_hides_cached_tools() {
    let mut host = Fake {
        hide_catalog: true,
        cancel_enroll: true,
        stored: vec![json!({"name":"ticket_get"})],
        ..Fake::default()
    };
    let replies = drive(
        &mut host,
        vec![
            request(1, "tools/list", None),
            request(2, "tools/call", Some(A)),
        ],
    )
    .await;
    assert_eq!(names(&replies[0]), ["service_info"]);
    assert_eq!(replies[1]["error"]["code"], -32800);
    assert!(host.enrolls.is_empty());
    assert_eq!(host.exchanges, 0);
}

fn request(id: u64, method: &str, conversation: Option<&str>) -> Value {
    let mut request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":{
        "name":"service_info","arguments":{},"_meta":{"conversation":conversation}
    }});
    stamp_deadline(&mut request, Instant::now() + Duration::from_secs(10)).unwrap();
    request
}

/// The front end: send each request in turn and collect each reply; the stream
/// closes when this returns, so the broker sees the end of input.
async fn front_end(front: DuplexStream, requests: Vec<Value>) -> Vec<Value> {
    let (front_reader, mut front_writer) = tokio::io::split(front);
    let mut front_reader = BufReader::new(front_reader);
    write_frame(&mut front_writer, &json!({"origin":ORIGIN}))
        .await
        .unwrap();
    assert_eq!(
        read_value(&mut front_reader).await.unwrap(),
        json!({"ready":true})
    );
    let mut replies = Vec::new();
    for request in requests {
        // A closed broker refuses the write or the read.
        if write_frame(&mut front_writer, &request).await.is_err() {
            break;
        }
        let Ok(reply) = read_value(&mut front_reader).await else {
            break;
        };
        replies.push(reply);
    }
    replies
}

/// Send each request in turn and collect each reply; then close the front end.
async fn drive(host: &mut Fake, requests: Vec<Value>) -> Vec<Value> {
    let (front, back) = duplex(64 * 1024);
    let client = front_end(front, requests);
    // The broker end closes when `serve` returns, as in the host.
    let broker = async move {
        let (back_reader, mut back_writer) = tokio::io::split(back);
        let mut back_reader = BufReader::new(back_reader);
        serve(host, ORIGIN, &mut back_reader, &mut back_writer).await
    };
    let (replies, served) = tokio::join!(client, broker);
    served.unwrap();
    replies
}

fn names(reply: &Value) -> Vec<&str> {
    let tools = reply["result"]["tools"].as_array().unwrap();
    tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect()
}

#[tokio::test]
async fn each_conversation_enrolls_once_and_the_catalog_grows_after_the_first_call() {
    let mut host = Fake::default();
    let replies = drive(
        &mut host,
        vec![
            request(1, "tools/list", None),
            request(2, "tools/call", Some(A)),
            request(3, "tools/call", Some(A)),
            request(4, "tools/call", Some(B)),
            request(5, "tools/list", None),
            request(6, "tools/call", None),
        ],
    )
    .await;
    assert_eq!(names(&replies[0]), ["service_info"]);
    assert_eq!(replies[1]["result"]["conversation"], A);
    assert_eq!(replies[3]["result"]["conversation"], B);
    assert_eq!(names(&replies[4]), ["service_info", "task_create", "ticket_get"]);
    assert!(replies[5].to_string().contains("NO_SESSION_ID"));
    let expected = [A, B].map(|id| Uuid::parse_str(id).unwrap());
    assert_eq!(host.enrolls, expected);
    assert_eq!(host.exchanges, 3);
}

#[tokio::test]
async fn full_channel_reports_an_enrollment_diagnostic_and_keeps_serving_existing_threads() {
    let mut requests = full_channel_requests();
    requests.push(conversation_call(99, 1));
    let mut host = Fake::default();
    let replies = drive(&mut host, requests).await;

    let refused = &replies[CONVERSATION_LIMIT];
    assert_enrollment_diagnostic(refused);
    assert_eq!(host.enrolls.len(), CONVERSATION_LIMIT);
    assert_eq!(host.exchanges, CONVERSATION_LIMIT + 1);
}

#[tokio::test]
async fn full_shared_channel_preserves_live_and_replay_entries_and_allows_resume() {
    let last = CONVERSATION_LIMIT + 1;
    let mut requests = full_channel_requests();
    requests.extend([
        conversation_call(101, last),
        conversation_call(102, last),
        conversation_call(103, 3),
        conversation_call(104, 1),
        conversation_call(105, 2),
    ]);
    let held = |detached: &[usize]| {
        (1..=last)
            .filter(|n| !detached.contains(n))
            .map(|n| Uuid::from_u128(n as u128))
            .collect()
    };
    let mut host = Fake {
        inventories: RefCell::new([held(&[]), held(&[1]), held(&[1, 2]), held(&[3])].into()),
        replay: [Uuid::from_u128(1)].into(),
        ..Fake::default()
    };
    let replies = drive(&mut host, requests).await;
    assert_eq!(replies.len(), last + 5);
    assert_enrollment_diagnostic(&replies[CONVERSATION_LIMIT]);
    assert_enrollment_diagnostic(&replies[last]);
    let resumed = [last, 3, 1, 2].map(|n| Uuid::from_u128(n as u128));
    for (reply, thread) in replies[last + 1..].iter().zip(resumed) {
        assert_eq!(reply["result"]["conversation"], thread.to_string());
    }
    assert_eq!(
        &host.enrolls[CONVERSATION_LIMIT..],
        &[resumed[0], resumed[3]]
    );
    assert!(host.revoked.is_empty());
    assert!(host.inventories.borrow().is_empty());
    assert_eq!(host.exchanges, CONVERSATION_LIMIT + 4);
}

fn full_channel_requests() -> Vec<Value> {
    (1..=CONVERSATION_LIMIT + 1)
        .map(|n| conversation_call(n as u64, n))
        .collect()
}

fn conversation_call(id: u64, number: usize) -> Value {
    let thread = Uuid::from_u128(number as u128).to_string();
    request(id, "tools/call", Some(&thread))
}

#[tokio::test]
async fn failed_enrollment_reports_a_diagnostic_before_dispatch() {
    let mut host = Fake {
        fail_enroll: true,
        ..Fake::default()
    };
    let replies = drive(&mut host, vec![request(1, "tools/call", Some(A))]).await;
    assert_enrollment_diagnostic(&replies[0]);
    assert_eq!(host.enrolls.len(), 1);
    assert_eq!(host.exchanges, 0);
}

fn assert_enrollment_diagnostic(reply: &Value) {
    let error = &reply["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "CHECKLIST_UNAVAILABLE");
    let diagnostic_id = error["details"]["diagnostic_id"].as_str().unwrap();
    assert!(Uuid::parse_str(diagnostic_id).is_ok());
    assert_eq!(error["details"].as_object().unwrap().len(), 1);
}

#[tokio::test]
async fn a_failed_recheck_closes_the_channel_before_any_dispatch() {
    let mut host = Fake {
        refuse: true,
        ..Fake::default()
    };
    let replies = drive(
        &mut host,
        vec![
            request(1, "tools/call", Some(A)),
            request(2, "tools/call", Some(A)),
        ],
    )
    .await;
    assert_eq!(replies.len(), 1);
    assert!(replies[0].to_string().contains("EXTRA_HOLDER"));
    assert!(host.enrolls.is_empty());
    assert_eq!(host.exchanges, 0);
}

#[tokio::test]
async fn the_stored_catalog_lists_before_the_first_enrollment_only() {
    let mut host = Fake {
        stored: vec![
            json!({"name":"ticket_list"}),
            json!({"name":"service_info"}),
        ],
        ..Fake::default()
    };
    let replies = drive(
        &mut host,
        vec![
            request(1, "tools/list", None),
            request(2, "tools/call", Some(A)),
            request(3, "tools/list", None),
        ],
    )
    .await;
    assert_eq!(names(&replies[0]), ["service_info", "ticket_list"]);
    assert_eq!(names(&replies[2]), ["service_info", "task_create", "ticket_get"]);
    assert!(host.enrolls.len() == 1 && host.exchanges == 1);
}

#[tokio::test]
async fn both_container_catalogs_follow_host_git_availability() {
    for git in [false, true] {
        let mut host = Fake {
            git,
            stored: vec![json!({"name":"work_source_capture"})],
            ..Fake::default()
        };
        let replies = drive(
            &mut host,
            vec![
                request(1, "tools/list", None),
                request(2, "tools/call", Some(A)),
                request(3, "tools/list", None),
            ],
        )
        .await;
        assert_eq!(names(&replies[0]).contains(&"work_source_capture"), git);
        assert_eq!(names(&replies[2]).contains(&"work_source_capture"), git);
    }
}

#[tokio::test]
async fn read_only_channel_filters_catalog_and_refuses_mutations() {
    let mut host = Fake {
        ro: true,
        stored: vec![
            json!({"name":"task_list","annotations":{"readOnlyHint":true}}),
            json!({"name":"task_create","annotations":{"readOnlyHint":false}}),
        ],
        ..Fake::default()
    };
    let call_tool = |id, name| {
        let mut req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
            "name":name,"arguments":{},"_meta":{"conversation":A}
        }});
        stamp_deadline(&mut req, Instant::now() + Duration::from_secs(10)).unwrap();
        req
    };
    let replies = drive(
        &mut host,
        vec![
            request(1, "tools/list", None),
            call_tool(2, "ticket_get"),
            call_tool(3, "task_create"),
            call_tool(4, "unknown_tool"),
            request(5, "tools/list", None),
        ],
    )
    .await;
    assert_eq!(names(&replies[0]), ["service_info", "task_list"]);
    assert_eq!(replies[1]["result"]["conversation"], A);
    assert!(replies[2].to_string().contains("READ_ONLY_CLI_CHANNEL"));
    assert!(replies[3].to_string().contains("READ_ONLY_CLI_CHANNEL"));
    assert_eq!(names(&replies[4]), ["service_info", "ticket_get"]);
    assert_eq!(host.exchanges, 1);
}
