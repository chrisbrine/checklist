use super::super::asset::{attachment_stage_failure, take_external_source};
use crate::source::{SourceCapture, failure::{CaptureFailure, refusal}};
#[cfg(unix)]
use crate::{StagedFile, source::failure::stage_failure};
#[cfg(unix)]
use base64::{Engine, engine::general_purpose::STANDARD};
#[cfg(unix)]
use checklist_domain::evidence_wire::client::{
    ExternalTarget, file_inspected_content, inline_base64_content, inline_utf8_content,
};
use checklist_domain::{
    evidence_wire::client::{
        build_workspace_reference, external_ref_arguments, external_ref_proof_input,
        extract_hashed_workspace_file, format_utc_rfc3339, validate_common_asset_args,
    },
    identity::{Digest, identifier_valid},
};
use serde_json::{Map, Value, json};
#[cfg(unix)]
use std::io::Read;
use std::{sync::Arc, time::{SystemTime, UNIX_EPOCH}};
#[cfg(unix)]
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::UnixStream};
use tokio::time::Instant;

#[cfg(unix)]
const INLINE_INSPECT_LIMIT: u64 = 64 * 1024;

pub struct ExternalRefInput {
    path: String, name: String, expected: Option<Digest>, args: Map<String, Value>,
}

impl ExternalRefInput {
    pub fn is_external_reference(args: &Map<String, Value>) -> bool {
        args.get("mode").and_then(Value::as_str) == Some("external_reference")
    }

    pub fn new(mut args: Map<String, Value>) -> Result<Self, CaptureFailure> {
        let invalid = || refusal("INVALID_INPUT");
        let (path, name) = take_external_source(&mut args)?;
        let expected = args.remove("expected_sha256").map(serde_json::from_value).transpose().map_err(|_| invalid())?;
        validate_common_asset_args(&args, true, identifier_valid).ok_or_else(invalid)?;
        Ok(Self { path, name, expected, args })
    }

    pub async fn stage_hash(
        &self, source: &Arc<dyn SourceCapture>, (workspace_id, root_fp): (&str, &str), deadline: Instant,
    ) -> Result<Value, CaptureFailure> {
        let (stage, path) = (Arc::clone(source), self.path.clone());
        let hashed = tokio::task::spawn_blocking(move || stage.hash_workspace_file(&path, deadline))
            .await.map_err(|_| refusal("FILE_ACCESS_REQUIRED"))?.map_err(attachment_stage_failure)?;
        let (relative, size, sha256) = extract_hashed_workspace_file(&hashed).ok_or_else(|| refusal("SOURCE_CHANGED"))?;
        let digest: Digest = serde_json::from_value(json!(sha256)).map_err(|_| refusal("SOURCE_CHANGED"))?;
        if self.expected.is_some_and(|expected| expected != digest) { return Err(refusal("SOURCE_CHANGED")); }
        let proof = Digest::hash(external_ref_proof_input(workspace_id, root_fp, relative, size, sha256).as_bytes());
        let reference = build_workspace_reference(
            (relative, size, sha256), (workspace_id, root_fp),
            format_utc_rfc3339(unix_secs()), &hashed["evidence_class"], &proof.to_string(),
        );
        Ok(external_ref_arguments(&self.args, &self.name, &digest.to_string(), reference))
    }
}

fn unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

#[cfg(unix)]
fn report_failure((code, message, details): (&'static str, Option<&'static str>, Value)) -> CaptureFailure {
    match message {
        Some(msg) => CaptureFailure::RefusedDetailed { code: code.into(), message: msg.into(), details },
        None => refusal(code),
    }
}

#[cfg(unix)]
pub async fn inspect_external_ref_data(
    source: &Arc<dyn SourceCapture>, (workspace_id, root_fp): (&str, &str), data: &mut Value, deadline: Instant,
) -> Result<(), CaptureFailure> {
    let target = ExternalTarget::from_data(data).ok_or_else(|| refusal("FILE_ACCESS_REQUIRED"))?;
    if let Some((code, message, details)) = target.scope_mismatch_error(workspace_id, root_fp) {
        return Err(CaptureFailure::RefusedDetailed { code: code.into(), message: message.into(), details });
    }
    let (spec, stage) = (target.inspect_spec(), Arc::clone(source));
    let (staged, report) = tokio::task::spawn_blocking(move || stage.inspect_workspace_file(&spec, deadline))
        .await.map_err(|_| refusal("FILE_ACCESS_REQUIRED"))?.map_err(stage_failure)?;
    if let Some(err) = target.inspect_report_error(&report) { return Err(report_failure(err)); }
    let file = staged.ok_or_else(|| refusal("FILE_ACCESS_REQUIRED"))?;
    let range_sha = report["range_sha256"].as_str().ok_or_else(|| refusal("FILE_ACCESS_REQUIRED"))?;
    let content = materialize_inspected(source, file, target.length(), range_sha, deadline).await?;
    let inspected_at = format_utc_rfc3339(unix_secs());
    let proof_digest = Digest::hash(target.inspection_proof_input(&inspected_at).as_bytes()).to_string();
    target.apply_verified(data, content, inspected_at, &proof_digest);
    Ok(())
}

#[cfg(unix)]
async fn materialize_inspected(
    source: &Arc<dyn SourceCapture>, file: StagedFile, length: u64, range_sha: &str, deadline: Instant,
) -> Result<Value, CaptureFailure> {
    if length <= INLINE_INSPECT_LIMIT { return materialize_inline(file, length, range_sha); }
    materialize_stream(source, file, length, range_sha, deadline).await
}

#[cfg(unix)]
fn materialize_inline(mut file: StagedFile, length: u64, range_sha: &str) -> Result<Value, CaptureFailure> {
    let mut bytes = Vec::with_capacity(length as usize);
    file.read_to_end(&mut bytes).map_err(stage_failure)?;
    if bytes.len() as u64 != length { return Err(refusal("SOURCE_CHANGED")); }
    Ok(match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => inline_utf8_content(text, length, range_sha),
        other => inline_base64_content(
            STANDARD.encode(other.map_or_else(|e| e.into_bytes(), String::into_bytes)), length, range_sha,
        ),
    })
}

#[cfg(unix)]
async fn copy_to_stream(file: &mut StagedFile, stream: &mut UnixStream) -> Result<u64, CaptureFailure> {
    let (mut buf, mut written) = (vec![0_u8; 64 * 1024], 0_u64);
    loop {
        let n = file.read(&mut buf).map_err(stage_failure)?;
        if n == 0 { return Ok(written); }
        stream.write_all(&buf[..n]).await.map_err(|_| refusal("FILE_ACCESS_REQUIRED"))?;
        written += n as u64;
    }
}

#[cfg(unix)]
async fn materialize_stream(
    source: &Arc<dyn SourceCapture>, mut file: StagedFile, length: u64, range_sha: &str, deadline: Instant,
) -> Result<Value, CaptureFailure> {
    let access_err = |_| refusal("FILE_ACCESS_REQUIRED");
    let (mut stream, path) = source.attachment_file(length, deadline).map_err(access_err)?;
    if copy_to_stream(&mut file, &mut stream).await? != length { return Err(refusal("SOURCE_CHANGED")); }
    source.verify_attachment_workspace().map_err(access_err)?;
    stream.write_all(&[1]).await.map_err(access_err)?;
    let mut ack = [0_u8; 1];
    stream.read_exact(&mut ack).await.map_err(access_err)?;
    if ack != [1] { return Err(refusal("FILE_ACCESS_REQUIRED")); }
    Ok(file_inspected_content(path, length, range_sha))
}
