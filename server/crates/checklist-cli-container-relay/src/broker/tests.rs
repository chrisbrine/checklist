use super::*;
use crate::{Catalogs, DeclaredCatalogs, Supervisor};
use checklist_client::commands::mcp::channel::{stamp_deadline, write_frame};
use std::{cell::RefCell, collections::VecDeque, sync::Arc, time::Duration};
use tokio::io::{BufReader, DuplexStream, duplex};

const ORIGIN: &str = "https://checklist.example.test";
const A: &str = "11111111-2222-4333-8444-555555555555";
const B: &str = "66666666-7777-4888-8999-aaaaaaaaaaaa";
const WORKSPACE: &str = "/workspaces/project";

#[derive(Default)]
struct Fake {
    refuse: bool,
    hide_catalog: bool,
    cancel_enroll: bool,
    fail_enroll: bool,
    /// Each enrollment after this many fails, as `fail_enroll` makes every one fail.
    fail_after: Option<usize>,
    revoke_exchange: bool,
    /// Only the exchange with this number (from 1) is revoked.
    revoke_at: Option<usize>,
    /// The client cancels the exchange with this number (from 1).
    cancel_at: Option<usize>,
    git: bool,
    ro: bool,
    stored: Vec<Value>,
    inventories: RefCell<VecDeque<BTreeSet<Uuid>>>,
    replay: BTreeSet<Uuid>,
    enrolls: Vec<ConversationTarget>,
    revoked: Vec<Uuid>,
    exchanges: usize,
    /// The arguments of each call that reached its session, unchanged.
    forwarded: Vec<Value>,
    /// Each enrollment discovers a new copy of the catalog of its number, the last one
    /// for each later enrollment, when the list is not empty.
    discovered: Vec<Vec<Value>>,
    /// The stored catalogs that keep each discovered catalog, as `resume_or_enroll` does.
    catalogs: Option<Catalogs>,
    /// The tools that the host adds to each enrollment, as the container host does.
    host_tools: Vec<Value>,
    /// The shared catalog that each enrollment handed to the broker.
    handed: Vec<Arc<[Value]>>,
    /// Persisted declared listings across simulated broker restarts (CL-701).
    declared: Option<(DeclaredCatalogs, String)>,
    /// Whether this channel reconnected after a simulated host restart (CL-701).
    reconnected: bool,
    /// Optional off-thread recheck supervisor for CL-710 tests.
    supervisor: Option<Supervisor>,
    /// Optional delay inside `exchange` to exercise calls longer than the recheck bound.
    exchange_delay: Option<Duration>,
}

impl Host for Fake {
    type Session = ConversationTarget;

    async fn conversation(&self, request: &Value) -> Result<ConversationTarget, Refusal> {
        let meta = &request["params"]["_meta"];
        let conversation = meta["conversation"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or(Refusal::NoSessionId)?;
        let subagent = meta["subagent"].as_str().map(str::to_owned);
        Ok(ConversationTarget {
            conversation,
            subagent,
        })
    }

    async fn recheck(&self) -> Result<(), Refusal> {
        if let Some(supervisor) = &self.supervisor {
            return supervisor.check().await;
        }
        if self.refuse {
            Err(Refusal::ExtraHolder)
        } else {
            Ok(())
        }
    }

    fn close(&self) {
        self.supervisor.iter().for_each(Supervisor::close);
    }

    async fn prepare_discovery(&self) {
        if let Some(supervisor) = &self.supervisor {
            let _ = supervisor.check().await;
        }
    }

    fn discovery_current(&self) -> bool {
        !self.hide_catalog
            && self
                .supervisor
                .as_ref()
                .is_none_or(|sup| sup.is_verified_nonblocking().is_ok())
    }

    fn declared_catalog(&self) -> (DeclaredSnapshot, bool) {
        let snapshot = self
            .declared
            .as_ref()
            .map_or_else(DeclaredSnapshot::default, |(store, key)| store.get(key));
        (snapshot, self.reconnected)
    }

    fn remember_declared(&self, snapshot: DeclaredSnapshot) {
        if let Some((store, key)) = &self.declared {
            store.remember(key, snapshot);
        }
    }

    fn stored_catalog(&self) -> Tools {
        Tools {
            shared: Arc::from(self.stored.as_slice()),
            ..Tools::default()
        }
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

    fn can_release_checkout(&self, session: &mut ConversationTarget) -> bool {
        !self.replay.contains(&session.conversation)
    }

    async fn enroll(
        &mut self,
        conversation: &ConversationTarget,
        _io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        _window: (&Value, Instant),
    ) -> io::Result<Enrollment<ConversationTarget>> {
        if self.cancel_enroll {
            return Ok(BeforeDispatch::Cancelled);
        }
        self.enrolls.push(conversation.clone());
        let fail = self.fail_after.is_some_and(|n| self.enrolls.len() > n);
        if self.fail_enroll || fail {
            let err = EnrollRefusal::other("test_enrollment");
            return Ok(BeforeDispatch::Finished(Err(err)));
        }
        let number = self.enrolls.len().min(self.discovered.len());
        let mut tools = number.checked_sub(1).map_or_else(
            || {
                vec![
                    json!({"name":"ticket_get","annotations":{"readOnlyHint":true}}),
                    json!({"name":"task_create","annotations":{"readOnlyHint":false}}),
                ]
            },
            |index| self.discovered[index].clone(),
        );
        tools.extend(
            self.stored
                .iter()
                .filter(|tool| tool["name"] == "work_source_capture")
                .cloned(),
        );
        let shared = match &self.catalogs {
            Some(catalogs) => catalogs.remember(WORKSPACE, tools),
            None => Arc::from(tools),
        };
        self.handed.push(Arc::clone(&shared));
        let mut tools = Tools {
            shared,
            ..Tools::default()
        };
        tools.host = self.host_tools.clone();
        Ok(BeforeDispatch::Finished(Ok((conversation.clone(), tools))))
    }

    async fn exchange(
        &mut self,
        session: &mut ConversationTarget,
        _io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        _deadline: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        self.exchanges += 1;
        if let Some(delay) = self.exchange_delay {
            tokio::time::sleep(delay).await;
        }
        self.forwarded.push(request["params"]["arguments"].clone());
        if self.cancel_at == Some(self.exchanges) {
            let cancelled = rpc_error(request["id"].clone(), REQUEST_CANCELLED, "cancelled");
            return Ok(Some((cancelled, Disposition::Continue)));
        }
        let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{"conversation":session.conversation,"subagent":session.subagent,"structuredContent":{}}});
        let disposition = if self.revoke_exchange || self.revoke_at == Some(self.exchanges) {
            Disposition::Revoked
        } else {
            Disposition::Continue
        };
        Ok(Some((reply, disposition)))
    }

    fn revoke(&mut self, session: &mut ConversationTarget) {
        self.revoked.push(session.conversation);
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
    assert_eq!(replies[1]["error"]["code"], REQUEST_CANCELLED);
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
        if request.get("cancel_request_id").is_some() {
            // A cancel gets no reply of its own.
            continue;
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
    assert_eq!(
        names(&replies[4]),
        ["service_info", "task_create", "ticket_get"]
    );
    assert!(replies[5].to_string().contains("NO_SESSION_ID"));
    let marks = replies.iter().map(list_changes::marked).collect::<Vec<_>>();
    assert_eq!(marks, [false, true, false, false, false, false]);
    let expected = [A, B].map(|id| ConversationTarget::root(Uuid::parse_str(id).unwrap()));
    assert_eq!(host.enrolls, expected);
    assert_eq!(host.exchanges, 3);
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

async fn assert_recheck_closed_before_dispatch(host: &mut Fake, expected_code: &str) {
    let replies = drive(
        host,
        vec![
            request(1, "tools/call", Some(A)),
            request(2, "tools/call", Some(A)),
        ],
    )
    .await;
    assert_eq!(replies.len(), 1);
    supervisor::assert_not_sent(
        &replies[0],
        expected_code,
        "Connect the Checklist MCP server again.",
    );
    assert!(host.enrolls.is_empty());
    assert_eq!(host.exchanges, 0);
}

#[tokio::test]
async fn a_failed_recheck_closes_the_channel_before_any_dispatch() {
    let mut host = Fake {
        refuse: true,
        ..Fake::default()
    };
    assert_recheck_closed_before_dispatch(&mut host, "EXTRA_HOLDER").await;
}

#[tokio::test]
async fn both_container_catalogs_follow_host_git_availability() {
    for git in [false, true] {
        let mut host = Fake {
            git,
            stored: vec![json!({"name":"work_source_capture"})],
            ..Fake::default()
        };
        let replies = list_around_enrollment(&mut host).await;
        assert_eq!(names(&replies[0]).contains(&"work_source_capture"), git);
        assert_eq!(names(&replies[2]).contains(&"work_source_capture"), git);
    }
}

async fn list_around_enrollment(host: &mut Fake) -> Vec<Value> {
    drive(
        host,
        vec![
            request(1, "tools/list", None),
            request(2, "tools/call", Some(A)),
            request(3, "tools/list", None),
        ],
    )
    .await
}

#[tokio::test]
async fn read_only_channel_filters_catalog_and_refuses_mutations() {
    let ro = |name, ro| json!({"name":name,"annotations":{"readOnlyHint":ro}});
    let mut host = Fake {
        ro: true,
        stored: vec![ro("task_list", true), ro("task_create", false)],
        ..Fake::default()
    };
    let call = |(id, name)| {
        let mut req = request(id, "tools/call", Some(A));
        req["params"]["name"] = json!(name);
        req
    };
    let mut reqs = vec![request(1, "tools/list", None)];
    reqs.extend([(2, "ticket_get"), (3, "task_create"), (4, "unknown_tool")].map(call));
    reqs.push(request(5, "tools/list", None));
    let replies = drive(&mut host, reqs).await;
    assert_eq!(names(&replies[0]), ["service_info", "task_list"]);
    assert_eq!(replies[1]["result"]["conversation"], A);
    for reply in &replies[2..=3] {
        let res = &reply["result"];
        let text = res["content"][0]["text"].as_str().unwrap();
        let data = &res["structuredContent"];
        let rec = &data["recovery"];
        let adv = rec["retry"]["advice"].as_str().unwrap();
        assert!(text.starts_with("READ_ONLY_CLI_CHANNEL: Checklist did not send this call"));
        assert!(text.ends_with("Run mutating tools from an active agent MCP session."));
        assert_eq!(data["error"]["code"], "READ_ONLY_CLI_CHANNEL");
        assert_eq!(data["write_outcome"], "rejected_before_execution");
        assert_eq!(rec["affected"]["resource"], "channel");
        assert_eq!(rec["retry"]["retryable"], false);
        assert_eq!(rec["retry"]["intent_policy"], "do_not_retry");
        assert!(adv.contains("does not help") && adv.contains("active agent MCP session"));
    }
    assert_eq!(names(&replies[4]), ["service_info", "ticket_get"]);
    assert_eq!(host.exchanges, 1);
}

mod list_changes;
mod schema_refresh;
mod supervisor;
mod targets;
