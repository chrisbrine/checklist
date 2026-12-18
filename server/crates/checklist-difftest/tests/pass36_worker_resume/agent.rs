//! One worker conversation over the installed MCP client, with its scoped-read count and the
//! shared call and decision log (CL-663).

use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Tools that only read. A scoped read is one of these calls.
const READS: &[&str] = &[
    "my_work",
    "work_resume",
    "task_context",
    "task_get",
    "epic_list",
    "human_request_get",
    "session_inbox",
    "work_submit_prepare",
    "work_validate",
    "review_prepare_assessment",
    "review_context",
];

/// One logged step: the call an agent made and the decision it took from the reply.
struct Step {
    actor: String,
    phase: String,
    tool: String,
    inputs: String,
    returned: String,
    decision: String,
}

/// The ordered call and decision log every agent in one scenario appends to.
#[derive(Clone, Default)]
pub(crate) struct Trace(Arc<Mutex<Vec<Step>>>);

impl Trace {
    fn push(&self, step: Step) {
        self.0.lock().unwrap().push(step);
    }

    /// Log a call made outside the MCP, such as one on the signed owner HTTP route.
    pub(crate) fn record(&self, (actor, phase): (&str, &str), tool: &str, args: &Value) {
        self.push(Step {
            actor: actor.to_owned(),
            phase: phase.to_owned(),
            tool: tool.to_owned(),
            inputs: input_names(args),
            returned: String::new(),
            decision: String::new(),
        });
    }

    /// Record what the last call returned and the decision it led to.
    pub(crate) fn decide(&self, returned: &str, decision: &str) {
        let mut steps = self.0.lock().unwrap();
        let last = steps.last_mut().expect("a call before its decision");
        last.returned = returned.to_owned();
        last.decision = decision.to_owned();
    }

    /// Print the log as a Markdown table, the form the evidence report quotes.
    pub(crate) fn print(&self) {
        let steps = self.0.lock().unwrap();
        eprintln!("| # | Actor | Phase | Tool | Key inputs | Returned | Decision |");
        eprintln!("| --- | --- | --- | --- | --- | --- | --- |");
        for (n, s) in steps.iter().enumerate() {
            let row = [
                &s.actor,
                &s.phase,
                &s.tool,
                &s.inputs,
                &s.returned,
                &s.decision,
            ];
            eprintln!(
                "| {} | {} |",
                n + 1,
                row.map(|cell| cell.as_str()).join(" | ")
            );
        }
    }
}

/// Argument names only: values can carry a claim token, which the log never keeps.
fn input_names(args: &Value) -> String {
    let names: Vec<&str> = args
        .as_object()
        .map(|map| map.keys().map(String::as_str).collect())
        .unwrap_or_default();
    names.join(", ")
}

pub(crate) struct Agent {
    label: String,
    mcp: Mcp,
    trace: Trace,
    phase: String,
    reads: usize,
}

impl Agent {
    pub(crate) fn new(label: &str, mcp: Mcp, trace: Trace) -> Self {
        let (label, phase) = (label.to_owned(), String::new());
        Self {
            label,
            mcp,
            trace,
            phase,
            reads: 0,
        }
    }

    pub(crate) fn label(&self) -> &str {
        &self.label
    }

    /// Name the scenario phase for the calls that follow.
    pub(crate) fn phase(&mut self, phase: &str) {
        phase.clone_into(&mut self.phase);
    }

    /// Scoped reads made since this conversation started.
    pub(crate) fn reads(&self) -> usize {
        self.reads
    }

    pub(crate) fn decide(&self, returned: &str, decision: &str) {
        self.trace.decide(returned, decision);
    }

    /// One `tools/call` through the installed client; the raw MCP result.
    pub(crate) async fn call(&mut self, tool: &str, args: Value) -> Value {
        if READS.contains(&tool) {
            self.reads += 1;
        }
        self.trace.record((&self.label, &self.phase), tool, &args);
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": args}});
        let reply = self.mcp.exchange(request).await;
        assert_eq!(reply["jsonrpc"], "2.0", "{reply}");
        reply
    }

    /// A call that must succeed; its structured content.
    pub(crate) async fn ok(&mut self, tool: &str, args: Value) -> Value {
        let reply = self.call(tool, args).await;
        let result = &reply["result"];
        assert!(
            reply.get("error").is_none() && result["isError"] != true,
            "{tool}: {reply}"
        );
        result["structuredContent"].clone()
    }

    /// A call that the service must refuse; its error object.
    pub(crate) async fn refused(&mut self, tool: &str, args: Value) -> Value {
        let reply = self.call(tool, args).await;
        if let Some(error) = reply.get("error") {
            return error.clone();
        }
        assert_eq!(
            reply["result"]["isError"], true,
            "{tool} must fail: {reply}"
        );
        reply["result"]["structuredContent"]["error"].clone()
    }
}
