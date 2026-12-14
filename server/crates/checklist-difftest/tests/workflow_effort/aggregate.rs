use super::metrics::{
    BaselineReport, DiscoverySample, DiscoverySummary, ReportMetadata, RoleCostRanking,
    RoleStepCost, RunRecord, StepCounts, StepSample, StepSummary, TimingSummary, TrafficTally,
    WorkflowSummary,
};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) fn percentile_nearest_rank(samples: &[u64], pct: usize) -> u64 {
    assert!(
        !samples.is_empty(),
        "percentile requires at least one sample"
    );
    assert!((1..=100).contains(&pct), "percentile must be in 1..=100");
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let idx = (sorted.len() * pct).div_ceil(100).saturating_sub(1);
    sorted[idx]
}

pub(super) fn percentile_ms(samples: &[u64], pct: usize) -> f64 {
    let us = percentile_nearest_rank(samples, pct);
    ((us as f64) / 10.0).round() / 100.0
}

fn timing_from_us(client: &[u64], service: &[u64], driver: &[u64]) -> TimingSummary {
    TimingSummary {
        client_p50_ms: percentile_ms(client, 50),
        client_p95_ms: percentile_ms(client, 95),
        service_p50_ms: percentile_ms(service, 50),
        service_p95_ms: percentile_ms(service, 95),
        driver_p50_ms: percentile_ms(driver, 50),
        driver_p95_ms: percentile_ms(driver, 95),
        model_ms: 0.0,
    }
}

pub(super) fn aggregate_report(
    metadata: ReportMetadata,
    scenario_inputs: Value,
    runs: &[RunRecord],
) -> BaselineReport {
    assert!(!runs.is_empty(), "at least one measured run is required");
    let discovery = aggregate_discovery(runs);
    let workflows = aggregate_workflows(runs);
    let role_rankings = rank_costs_by_role(&discovery, &workflows);
    BaselineReport {
        metadata,
        scenario_inputs,
        discovery,
        workflows,
        role_rankings,
    }
}

fn aggregate_discovery(runs: &[RunRecord]) -> Vec<DiscoverySummary> {
    (0..runs[0].discovery.len())
        .map(|idx| {
            let samples: Vec<&DiscoverySample> = runs.iter().map(|r| &r.discovery[idx]).collect();
            let mut counts = samples[0].counts.clone();
            let wire: Vec<u64> = samples
                .iter()
                .map(|s| s.counts.response_wire_bytes)
                .collect();
            counts.response_wire_bytes = percentile_nearest_rank(&wire, 50);
            let client: Vec<u64> = samples.iter().map(|s| s.client_us).collect();
            let service: Vec<u64> = samples.iter().map(|s| s.service_us).collect();
            let driver: Vec<u64> = samples.iter().map(|s| s.driver_us).collect();
            DiscoverySummary {
                counts,
                timing: timing_from_us(&client, &service, &driver),
            }
        })
        .collect()
}

fn aggregate_workflows(runs: &[RunRecord]) -> Vec<WorkflowSummary> {
    (0..runs[0].workflows.len())
        .map(|wf_idx| aggregate_one_workflow(runs, wf_idx))
        .collect()
}

fn aggregate_one_workflow(runs: &[RunRecord], wf_idx: usize) -> WorkflowSummary {
    let first = &runs[0].workflows[wf_idx];
    let steps: Vec<StepSummary> = (0..first.steps.len())
        .map(|s_idx| aggregate_step(runs, wf_idx, s_idx))
        .collect();
    let sum_us = |f: fn(&StepSample) -> u64| -> Vec<u64> {
        runs.iter()
            .map(|r| r.workflows[wf_idx].steps.iter().map(f).sum())
            .collect()
    };
    let mut tally = TrafficTally::default();
    for step in &steps {
        tally.add(&step.counts.tally);
    }
    WorkflowSummary {
        id: first.id.clone(),
        group: first.group.clone(),
        primary_role: first.primary_role.clone(),
        tally,
        timing: timing_from_us(
            &sum_us(|s| s.client_us),
            &sum_us(|s| s.service_us),
            &sum_us(|s| s.driver_us),
        ),
        steps,
    }
}

fn aggregate_step(runs: &[RunRecord], wf_idx: usize, step_idx: usize) -> StepSummary {
    let samples: Vec<&StepSample> = runs
        .iter()
        .map(|r| &r.workflows[wf_idx].steps[step_idx])
        .collect();
    let first = &samples[0].counts;
    let med = |f: fn(&TrafficTally) -> u64| {
        let vals: Vec<u64> = samples.iter().map(|s| f(&s.counts.tally)).collect();
        percentile_nearest_rank(&vals, 50)
    };
    let client: Vec<u64> = samples.iter().map(|s| s.client_us).collect();
    let service: Vec<u64> = samples.iter().map(|s| s.service_us).collect();
    let driver: Vec<u64> = samples.iter().map(|s| s.driver_us).collect();
    StepSummary {
        counts: StepCounts {
            role: first.role.clone(),
            step: first.step.clone(),
            tool: first.tool.clone(),
            tally: TrafficTally {
                mcp_calls: med(|t| t.mcp_calls),
                http_requests: med(|t| t.http_requests),
                http_classes: first.tally.http_classes.clone(),
                operation_waits: med(|t| t.operation_waits),
                retries: med(|t| t.retries),
                request_bytes: med(|t| t.request_bytes),
                response_wire_bytes: med(|t| t.response_wire_bytes),
                structured_content_bytes: med(|t| t.structured_content_bytes),
            },
        },
        timing: timing_from_us(&client, &service, &driver),
    }
}

fn rank_costs_by_role(
    discovery: &[DiscoverySummary],
    workflows: &[WorkflowSummary],
) -> Vec<RoleCostRanking> {
    let mut by_role: BTreeMap<String, Vec<RoleStepCost>> = BTreeMap::new();
    for wf in workflows {
        for step in &wf.steps {
            let c = &step.counts;
            let t = &c.tally;
            by_role
                .entry(c.role.clone())
                .or_default()
                .push(RoleStepCost {
                    workflow: wf.id.clone(),
                    step: c.step.clone(),
                    tool: c.tool.clone(),
                    mcp_calls: t.mcp_calls,
                    http_requests: t.http_requests,
                    retries: t.retries,
                    request_bytes: t.request_bytes,
                    response_wire_bytes: t.response_wire_bytes,
                    structured_content_bytes: t.structured_content_bytes,
                    service_p50_ms: step.timing.service_p50_ms,
                    client_p50_ms: step.timing.client_p50_ms,
                });
        }
    }
    ["worker", "coordinator", "reviewer"]
        .into_iter()
        .filter_map(|role| build_role_ranking(role, discovery, by_role.remove(role)?))
        .collect()
}

fn build_role_ranking(
    role: &str,
    discovery: &[DiscoverySummary],
    entries: Vec<RoleStepCost>,
) -> Option<RoleCostRanking> {
    let disc = discovery.iter().find(|d| d.counts.role == role);
    let mut by_wire = entries.clone();
    by_wire.sort_by(|a, b| {
        b.response_wire_bytes
            .cmp(&a.response_wire_bytes)
            .then_with(|| a.workflow.cmp(&b.workflow))
            .then_with(|| a.step.cmp(&b.step))
    });
    by_wire.truncate(5);
    let mut by_latency = entries.clone();
    by_latency.sort_by(|a, b| {
        b.service_p50_ms
            .total_cmp(&a.service_p50_ms)
            .then_with(|| a.workflow.cmp(&b.workflow))
            .then_with(|| a.step.cmp(&b.step))
    });
    by_latency.truncate(5);
    let mut by_http = entries.clone();
    by_http.sort_by(|a, b| {
        b.http_requests
            .cmp(&a.http_requests)
            .then_with(|| b.mcp_calls.cmp(&a.mcp_calls))
            .then_with(|| b.response_wire_bytes.cmp(&a.response_wire_bytes))
    });
    by_http.truncate(5);
    Some(RoleCostRanking {
        role: role.to_owned(),
        discovery_wire_bytes: disc.map_or(0, |d| d.counts.response_wire_bytes),
        discovery_tools: disc.map_or(0, |d| d.counts.tool_count),
        total_mcp_calls: entries.iter().map(|e| e.mcp_calls).sum(),
        total_http_requests: entries.iter().map(|e| e.http_requests).sum(),
        total_retries: entries.iter().map(|e| e.retries).sum(),
        total_response_wire_bytes: entries.iter().map(|e| e.response_wire_bytes).sum(),
        total_structured_content_bytes: entries.iter().map(|e| e.structured_content_bytes).sum(),
        by_wire_bytes: by_wire,
        by_service_p50_ms: by_latency,
        by_http_requests: by_http,
    })
}
