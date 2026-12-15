use super::*;
use checklist_client::commands::mcp::channel::Disposition;
use serde_json::json;
use std::collections::VecDeque;

const CONV_A: &str = "11111111-2222-4333-8444-555555555555";
const CONV_B: &str = "66666666-7777-4888-8999-aaaaaaaaaaaa";
const CONV_C: &str = "99999999-8888-4777-8666-555555555555";

struct EnrollStep(bool, Vec<Value>, bool);

struct DynamicHost {
    stored: Vec<Value>,
    git: bool,
    notice: Arc<Mutex<CatalogNotice>>,
    steps: VecDeque<EnrollStep>,
    errors: VecDeque<bool>,
}

impl Host for DynamicHost {
    type Session = ConversationTarget;

    fn conversation(&self, req: &Value) -> Result<ConversationTarget, Refusal> {
        let id = req["params"]["_meta"]["conversation"].as_str();
        let id = id
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(Refusal::NoSessionId)?;
        Ok(ConversationTarget::root(id))
    }

    fn recheck(&self) -> Result<(), Refusal> {
        Ok(())
    }

    fn stored_catalog(&self) -> Vec<Value> {
        self.stored.clone()
    }

    fn git_capture_available(&self) -> bool {
        self.git
    }

    fn held_conversations(&self, _: Instant) -> Option<BTreeSet<Uuid>> {
        None
    }

    fn can_release_checkout(&self, _: &mut Self::Session) -> bool {
        true
    }

    async fn enroll(
        &mut self,
        conv: &ConversationTarget,
        _: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        _: (&Value, Instant),
    ) -> io::Result<Enrollment<Self::Session>> {
        let EnrollStep(dynamic, schemas, is_error) = self.steps.pop_front().expect("step");
        if dynamic {
            self.notice
                .lock()
                .unwrap()
                .observe_dynamic(&schemas, self.git);
        }
        self.errors.push_back(is_error);
        Ok(BeforeDispatch::Finished(Ok((conv.clone(), schemas))))
    }

    async fn exchange(
        &mut self,
        _: &mut Self::Session,
        _: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        req: Value,
        _: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        let err = self.errors.pop_front().unwrap_or(false);
        let reply = json!({"jsonrpc":"2.0","id":req["id"],"result":{"content":[],"isError":err}});
        Ok(Some((reply, Disposition::Continue)))
    }
}

fn call_req(id: u64, conv: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"service_info","arguments":{},"_meta":{"conversation":conv}}})
}

async fn run_dynamic(
    stored: Vec<Value>,
    git: bool,
    steps: Vec<EnrollStep>,
    reqs: &[Value],
    expected: usize,
) -> Vec<Value> {
    let notice = Arc::new(Mutex::new(CatalogNotice::default()));
    let mut host = DynamicHost {
        stored,
        git,
        notice: Arc::clone(&notice),
        steps: steps.into(),
        errors: VecDeque::new(),
    };
    drive(&mut host, notice, reqs, expected).await
}

#[tokio::test]
async fn dynamic_enrollment_capability_expansion_emits_single_tools_list_changed() {
    let base = vec![json!({"name":"task_get","annotations":{"readOnlyHint":true}})];
    let reqs = [list_req(1), call_req(2, CONV_A), list_req(3)];
    let steps = vec![EnrollStep(true, sample_catalog(), false)];
    let seen = run_dynamic(base.clone(), true, steps, &reqs, 4).await;
    assert!(!has_capture(&tool_names(&seen[0])));
    assert_eq!(seen[2]["method"], "notifications/tools/list_changed");
    assert!(has_capture(&tool_names(&seen[3])));

    let reqs = [list_req(1), call_req(2, CONV_A)];
    let steps = vec![EnrollStep(true, sample_catalog(), true)];
    let seen = run_dynamic(base, true, steps, &reqs, 3).await;
    assert_eq!(seen[1]["result"]["isError"], true);
    assert_eq!(seen[2]["method"], "notifications/tools/list_changed");
}

#[tokio::test]
async fn later_dynamic_enrollment_emits_list_changed_only_when_capabilities_expand() {
    let base = vec![json!({"name":"task_get","annotations":{"readOnlyHint":true}})];
    let steps = vec![
        EnrollStep(false, base.clone(), false),
        EnrollStep(true, sample_catalog(), false),
        EnrollStep(true, sample_catalog(), false),
    ];
    let reqs = [
        list_req(1),
        call_req(2, CONV_A),
        list_req(3),
        call_req(4, CONV_B),
        list_req(5),
        call_req(6, CONV_C),
    ];
    let seen = run_dynamic(base.clone(), true, steps, &reqs, 8).await;
    assert_eq!(seen[2]["method"], "notifications/tools/list_changed");
    assert!(!has_capture(&tool_names(&seen[3])));
    assert_eq!(seen[5]["method"], "notifications/tools/list_changed");
    assert!(has_capture(&tool_names(&seen[6])));
    assert_eq!(seen[7]["id"], 6);

    let steps = vec![
        EnrollStep(false, base.clone(), false),
        EnrollStep(true, sample_catalog(), false),
    ];
    let reqs = [
        list_req(1),
        call_req(2, CONV_A),
        list_req(3),
        call_req(4, CONV_B),
    ];
    let seen = run_dynamic(base, false, steps, &reqs, 5).await;
    assert_eq!(seen[2]["method"], "notifications/tools/list_changed");
    assert!(!has_capture(&tool_names(&seen[3])));
    assert_eq!(seen[4]["id"], 4);
}
