#[cfg(test)]
use checklist_cli_capture::BoundWorkspace;
use checklist_cli_capture::{evidence_ops::*, evidence_workspace::InspectOutcome};
use checklist_cli_host::shim::supervised::CLI_PATH;
use checklist_client::commands::{BrokerBinding, Digest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(test)]
use std::io::Read;
use std::{fs::File, io::{self, Seek}, path::PathBuf};

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Op {
    #[default]
    Stage,
    EvidenceInit { base: PathBuf, task_id: String, attempt_id: String },
    EvidenceStage { base: PathBuf, task_id: String, attempt_id: String },
    Hash,
    Inspect { expected_size: u64, expected_sha256: String, offset: u64, length: u64 },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub user: (u32, u32), pub workspace: PathBuf, pub binding: BrokerBinding,
    pub path: String, pub limit: u64, pub budget_ms: u64,
    #[serde(default)]
    pub op: Op,
}

pub(super) fn invoke(request: &Request) -> io::Result<(File, u64, String)> {
    let (mut file, stderr) = invoke_raw(request)?;
    let (size, hash): (u64, Digest) = serde_json::from_slice(&stderr).map_err(|_| mac_refused())?;
    verify_mac_stage(&mut file, size, request.limit)?;
    Ok((file, size, hash.to_string()))
}

pub(super) fn invoke_op(request: &Request) -> io::Result<(File, Value)> {
    let (mut file, stderr) = invoke_raw(request)?;
    let value: Value = serde_json::from_slice(&stderr).map_err(|_| mac_refused())?;
    if let Some(code) = value["refused"].as_str() { return Err(mac_known_code(code)); }
    file.rewind()?;
    Ok((file, value))
}

fn invoke_raw(request: &Request) -> io::Result<(File, Vec<u8>)> {
    let encoded = serde_json::to_vec(request).map_err(|_| mac_refused())?;
    spawn_mac_stage(CLI_PATH, request.user, &encoded, request.budget_ms, |err| {
        serde_json::from_slice::<Value>(err).ok().and_then(|v| v["refused"].as_str().map(str::to_owned))
    })
}

pub(crate) fn run() -> io::Result<()> {
    let request: Request = serde_json::from_slice(&read_mac_frame()?).map_err(|_| mac_refused())?;
    let mut dest = mac_stdout_file()?;
    if matches!(request.op, Op::Stage) {
        let report = capture(request, mac_credential_ids(), &mut dest)?;
        return serde_json::to_writer(io::stderr().lock(), &report).map_err(io::Error::other);
    }
    let report = match run_mac_op(&request.to_mac(), mac_credential_ids(), &mut dest) {
        Ok(out) => mac_op_json(out),
        Err(error) => json!({"refused": mac_allowed_code(&error.to_string())}),
    };
    serde_json::to_writer(io::stderr().lock(), &report).map_err(io::Error::other)
}

impl Request {
    fn to_mac(&self) -> MacStageInput<'_> {
        let op = match &self.op {
            Op::Stage => MacOp::Stage,
            Op::EvidenceInit { base, task_id, attempt_id } => MacOp::EvidenceInit { base, task_id, attempt_id },
            Op::EvidenceStage { base, task_id, attempt_id } => MacOp::EvidenceStage { base, task_id, attempt_id },
            Op::Hash => MacOp::Hash,
            Op::Inspect { expected_size, expected_sha256, offset, length } =>
                MacOp::Inspect { expected_size: *expected_size, expected_sha256, offset: *offset, length: *length },
        };
        MacStageInput { user: self.user, workspace: &self.workspace, binding: &self.binding, path: &self.path, limit: self.limit, budget_ms: self.budget_ms, op }
    }
}

fn mac_op_json(out: MacOpOutput) -> Value {
    match out {
        MacOpOutput::EvidenceInit { evidence_dir, scratch_dir } => json!({"status": "ready", "evidence_dir": evidence_dir, "scratch_dir": scratch_dir}),
        MacOpOutput::EvidenceStage { size, sha256 } => json!({"size": size, "sha256": sha256}),
        MacOpOutput::Hash(h) => json!({"relative_path": h.relative_path, "size": h.size, "sha256": h.sha256, "evidence_class": h.evidence_class}),
        MacOpOutput::Inspect(InspectOutcome::Verified { relative_path, size, sha256, offset, length, range_sha256 }) =>
            json!({"status": "verified", "relative_path": relative_path, "size": size, "sha256": sha256, "offset": offset, "length": length, "range_sha256": range_sha256}),
        MacOpOutput::Inspect(InspectOutcome::Missing { relative_path }) => json!({"status": "missing", "relative_path": relative_path}),
        MacOpOutput::Inspect(InspectOutcome::Changed { relative_path, expected_size, actual_size, expected_sha256, actual_sha256 }) =>
            json!({"status": "changed", "relative_path": relative_path, "expected_size": expected_size, "actual_size": actual_size, "expected_sha256": expected_sha256, "actual_sha256": actual_sha256}),
    }
}

fn capture(request: Request, ids: [(u32, u32); 2], dest: &mut File) -> io::Result<(u64, String)> {
    mac_capture(request.user, &request.workspace, &request.binding, (&request.path, request.limit, request.budget_ms), ids, dest)
}

#[cfg(test)]
#[path = "stage_tests.rs"]
mod tests;
