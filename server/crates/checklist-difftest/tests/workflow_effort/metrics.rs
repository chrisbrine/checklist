use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct HttpClasses {
    pub(super) mcp: u64,
    pub(super) command_admission: u64,
    pub(super) object_upload: u64,
    pub(super) transfer_put: u64,
    pub(super) other: u64,
}

impl HttpClasses {
    pub(super) fn add(&mut self, other: &Self) {
        self.mcp += other.mcp;
        self.command_admission += other.command_admission;
        self.object_upload += other.object_upload;
        self.transfer_put += other.transfer_put;
        self.other += other.other;
    }

    pub(super) fn total(&self) -> u64 {
        self.mcp + self.command_admission + self.object_upload + self.transfer_put + self.other
    }

    pub(super) fn to_json(&self) -> Value {
        json!({
            "mcp": self.mcp,
            "command_admission": self.command_admission,
            "object_upload": self.object_upload,
            "transfer_put": self.transfer_put,
            "other": self.other,
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct TimingSummary {
    pub(super) client_p50_ms: f64,
    pub(super) client_p95_ms: f64,
    pub(super) service_p50_ms: f64,
    pub(super) service_p95_ms: f64,
    pub(super) driver_p50_ms: f64,
    pub(super) driver_p95_ms: f64,
    pub(super) model_ms: f64,
}

impl TimingSummary {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "client_p50_ms": self.client_p50_ms,
            "client_p95_ms": self.client_p95_ms,
            "service_p50_ms": self.service_p50_ms,
            "service_p95_ms": self.service_p95_ms,
            "driver_p50_ms": self.driver_p50_ms,
            "driver_p95_ms": self.driver_p95_ms,
            "model_ms": self.model_ms,
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct DiscoveryCounts {
    pub(super) role: String,
    pub(super) granted_roles: Vec<String>,
    pub(super) pages: u64,
    pub(super) tool_count: u64,
    pub(super) deprecated_field_tools: u64,
    pub(super) deprecated_fields: u64,
    pub(super) mcp_calls: u64,
    pub(super) http_requests: u64,
    pub(super) request_bytes: u64,
    pub(super) response_wire_bytes: u64,
    pub(super) tools_array_bytes: u64,
    pub(super) description_prose_bytes: u64,
    pub(super) input_schema_bytes: u64,
    /// Listed tools by description set label (CL-638): Work, Coordination, Review, Admin, none.
    pub(super) set_counts: [u64; 5],
}

#[derive(Clone, Debug)]
pub(super) struct DiscoverySample {
    pub(super) counts: DiscoveryCounts,
    pub(super) client_us: u64,
    pub(super) service_us: u64,
    pub(super) driver_us: u64,
}

#[derive(Clone, Debug)]
pub(super) struct DiscoverySummary {
    pub(super) counts: DiscoveryCounts,
    pub(super) timing: TimingSummary,
}

impl DiscoverySummary {
    pub(super) fn to_json(&self) -> Value {
        let c = &self.counts;
        json!({
            "role": c.role, "granted_roles": c.granted_roles, "pages": c.pages,
            "tool_count": c.tool_count, "deprecated_field_tools": c.deprecated_field_tools,
            "deprecated_fields": c.deprecated_fields, "mcp_calls": c.mcp_calls,
            "http_requests": c.http_requests, "request_bytes": c.request_bytes,
            "response_wire_bytes": c.response_wire_bytes,
            "tools_array_bytes": c.tools_array_bytes,
            "description_prose_bytes": c.description_prose_bytes,
            "input_schema_bytes": c.input_schema_bytes, "set_counts": c.set_counts,
            "timing": self.timing.to_json(),
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct TrafficTally {
    pub(super) mcp_calls: u64,
    pub(super) http_requests: u64,
    pub(super) http_classes: HttpClasses,
    pub(super) operation_waits: u64,
    pub(super) retries: u64,
    pub(super) request_bytes: u64,
    pub(super) response_wire_bytes: u64,
    pub(super) structured_content_bytes: u64,
}

impl TrafficTally {
    pub(super) fn add(&mut self, other: &Self) {
        self.mcp_calls += other.mcp_calls;
        self.http_requests += other.http_requests;
        self.http_classes.add(&other.http_classes);
        self.operation_waits += other.operation_waits;
        self.retries += other.retries;
        self.request_bytes += other.request_bytes;
        self.response_wire_bytes += other.response_wire_bytes;
        self.structured_content_bytes += other.structured_content_bytes;
    }

    fn insert_into(&self, obj: &mut serde_json::Map<String, Value>) {
        obj.insert("mcp_calls".into(), json!(self.mcp_calls));
        obj.insert("http_requests".into(), json!(self.http_requests));
        obj.insert("http_classes".into(), self.http_classes.to_json());
        obj.insert("operation_waits".into(), json!(self.operation_waits));
        obj.insert("retries".into(), json!(self.retries));
        obj.insert("request_bytes".into(), json!(self.request_bytes));
        obj.insert(
            "response_wire_bytes".into(),
            json!(self.response_wire_bytes),
        );
        obj.insert(
            "structured_content_bytes".into(),
            json!(self.structured_content_bytes),
        );
    }
}

#[derive(Clone, Debug)]
pub(super) struct StepCounts {
    pub(super) role: String,
    pub(super) step: String,
    pub(super) tool: String,
    pub(super) tally: TrafficTally,
}

#[derive(Clone, Debug)]
pub(super) struct StepSample {
    pub(super) counts: StepCounts,
    pub(super) client_us: u64,
    pub(super) service_us: u64,
    pub(super) driver_us: u64,
}

#[derive(Clone, Debug)]
pub(super) struct StepSummary {
    pub(super) counts: StepCounts,
    pub(super) timing: TimingSummary,
}

impl StepSummary {
    pub(super) fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("role".into(), json!(self.counts.role));
        obj.insert("step".into(), json!(self.counts.step));
        obj.insert("tool".into(), json!(self.counts.tool));
        self.counts.tally.insert_into(&mut obj);
        obj.insert("timing".into(), self.timing.to_json());
        Value::Object(obj)
    }
}

#[derive(Clone, Debug)]
pub(super) struct WorkflowRun {
    pub(super) id: String,
    pub(super) group: String,
    pub(super) primary_role: String,
    pub(super) steps: Vec<StepSample>,
}

#[derive(Clone, Debug)]
pub(super) struct WorkflowSummary {
    pub(super) id: String,
    pub(super) group: String,
    pub(super) primary_role: String,
    pub(super) tally: TrafficTally,
    pub(super) timing: TimingSummary,
    pub(super) steps: Vec<StepSummary>,
}

impl WorkflowSummary {
    pub(super) fn to_json(&self) -> Value {
        let steps: Vec<Value> = self.steps.iter().map(StepSummary::to_json).collect();
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), json!(self.id));
        obj.insert("group".into(), json!(self.group));
        obj.insert("primary_role".into(), json!(self.primary_role));
        self.tally.insert_into(&mut obj);
        obj.insert("timing".into(), self.timing.to_json());
        obj.insert("steps".into(), json!(steps));
        Value::Object(obj)
    }
}

#[derive(Clone, Debug)]
pub(super) struct RunRecord {
    pub(super) discovery: Vec<DiscoverySample>,
    pub(super) workflows: Vec<WorkflowRun>,
}

#[derive(Clone, Debug)]
pub(super) struct RoleStepCost {
    pub(super) workflow: String,
    pub(super) step: String,
    pub(super) tool: String,
    pub(super) mcp_calls: u64,
    pub(super) http_requests: u64,
    pub(super) retries: u64,
    pub(super) request_bytes: u64,
    pub(super) response_wire_bytes: u64,
    pub(super) structured_content_bytes: u64,
    pub(super) service_p50_ms: f64,
    pub(super) client_p50_ms: f64,
}

impl RoleStepCost {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "workflow": self.workflow, "step": self.step, "tool": self.tool,
            "mcp_calls": self.mcp_calls, "http_requests": self.http_requests,
            "retries": self.retries, "request_bytes": self.request_bytes,
            "response_wire_bytes": self.response_wire_bytes,
            "structured_content_bytes": self.structured_content_bytes,
            "service_p50_ms": self.service_p50_ms, "client_p50_ms": self.client_p50_ms,
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct RoleCostRanking {
    pub(super) role: String,
    pub(super) discovery_wire_bytes: u64,
    pub(super) discovery_tools: u64,
    pub(super) total_mcp_calls: u64,
    pub(super) total_http_requests: u64,
    pub(super) total_retries: u64,
    pub(super) total_response_wire_bytes: u64,
    pub(super) total_structured_content_bytes: u64,
    pub(super) by_wire_bytes: Vec<RoleStepCost>,
    pub(super) by_service_p50_ms: Vec<RoleStepCost>,
    pub(super) by_http_requests: Vec<RoleStepCost>,
}

impl RoleCostRanking {
    pub(super) fn to_json(&self) -> Value {
        let map = |items: &[RoleStepCost]| -> Vec<Value> {
            items.iter().map(RoleStepCost::to_json).collect()
        };
        json!({
            "role": self.role, "discovery_wire_bytes": self.discovery_wire_bytes,
            "discovery_tools": self.discovery_tools,
            "workflow_totals": {
                "mcp_calls": self.total_mcp_calls, "http_requests": self.total_http_requests,
                "retries": self.total_retries,
                "response_wire_bytes": self.total_response_wire_bytes,
                "structured_content_bytes": self.total_structured_content_bytes,
            },
            "top_by_wire_bytes": map(&self.by_wire_bytes),
            "top_by_service_p50_ms": map(&self.by_service_p50_ms),
            "top_by_http_requests": map(&self.by_http_requests),
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct ReportMetadata {
    pub(super) server_version: String,
    pub(super) client_version: String,
    pub(super) mcp_protocol: String,
    pub(super) postgres_version: String,
    pub(super) build_profile: String,
    pub(super) git_commit: String,
    pub(super) warmup_runs: usize,
    pub(super) measured_runs: usize,
}

impl ReportMetadata {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "schema_version": 1, "ticket": "CL-631",
            "server_version": self.server_version, "client_version": self.client_version,
            "mcp_protocol": self.mcp_protocol, "postgres_version": self.postgres_version,
            "build_profile": self.build_profile, "git_commit": self.git_commit,
            "warmup_runs": self.warmup_runs, "measured_runs": self.measured_runs,
            "transport": "https_mcp_streamable_http_plus_transfer_edge",
            "timing_model": "deterministic_synthetic_driver_zero_model_time",
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct BaselineReport {
    pub(super) metadata: ReportMetadata,
    pub(super) scenario_inputs: Value,
    pub(super) discovery: Vec<DiscoverySummary>,
    pub(super) workflows: Vec<WorkflowSummary>,
    pub(super) role_rankings: Vec<RoleCostRanking>,
}

impl BaselineReport {
    pub(super) fn to_json(&self) -> Value {
        let disc: Vec<Value> = self
            .discovery
            .iter()
            .map(DiscoverySummary::to_json)
            .collect();
        let wfs: Vec<Value> = self
            .workflows
            .iter()
            .map(WorkflowSummary::to_json)
            .collect();
        let ranks: Vec<Value> = self
            .role_rankings
            .iter()
            .map(RoleCostRanking::to_json)
            .collect();
        json!({
            "metadata": self.metadata.to_json(), "scenario_inputs": self.scenario_inputs,
            "discovery": disc, "workflows": wfs, "largest_cost_steps_by_role": ranks,
        })
    }
}
