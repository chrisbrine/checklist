//! Linux directory-operation dispatch, evidence workspace reply, and output warnings.

#[cfg(target_os = "linux")]
use super::{
    EVIDENCE_ROOT_NAME, InspectOutcome, InspectSpec, hash_file_from_dir, inspect_file_from_dir,
    prepare_evidence_dirs_at, refused, stage_file_from_dir, validate_evidence_target,
};
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
use std::{fs::File, io, path::Path};

const MAX_WARNINGS: usize = 50;
const MAX_WARNINGS_BYTES: usize = 16 * 1024;

#[cfg(target_os = "linux")]
struct DirOp<'a> {
    dir: &'a File,
    owner: (u32, u32),
    op: &'a Value,
}

#[cfg(target_os = "linux")]
impl<'a> DirOp<'a> {
    fn str(&self, key: &str) -> io::Result<&'a str> {
        self.op[key].as_str().ok_or_else(|| refused("INVALID_INPUT"))
    }

    fn u64(&self, key: &str) -> io::Result<u64> {
        self.op[key].as_u64().ok_or_else(|| refused("INVALID_INPUT"))
    }

    fn evidence_dir(&self) -> io::Result<File> {
        prepare_evidence_dirs_at(self.dir, Some(self.owner), self.str("task_id")?, self.str("attempt_id")?)
    }

    fn stage(&self, destination: &mut File, live: impl Fn() -> io::Result<()>) -> io::Result<Value> {
        let ev = self.evidence_dir()?;
        let (size, sha256) = stage_file_from_dir(&ev, self.str("path")?, self.u64("limit")?, destination, live)?;
        Ok(json!({"size": size, "sha256": sha256}))
    }

    fn hash(&self, live: impl Fn() -> io::Result<()>) -> io::Result<Value> {
        let h = hash_file_from_dir(self.dir, self.str("path")?, live)?;
        Ok(json!({"relative_path": h.relative_path, "size": h.size, "sha256": h.sha256, "evidence_class": h.evidence_class}))
    }

    fn inspect_spec(&self) -> io::Result<InspectSpec<'a>> {
        Ok(InspectSpec {
            relative_path: self.str("path")?,
            expected_size: self.u64("expected_size")?,
            expected_sha256: self.str("expected_sha256")?,
            offset: self.u64("offset")?,
            length: self.u64("length")?,
        })
    }

    fn inspect(&self, destination: &mut File, live: impl Fn() -> io::Result<()>) -> io::Result<Value> {
        let spec = self.inspect_spec()?;
        Ok(match inspect_file_from_dir(self.dir, &spec, destination, live)? {
            InspectOutcome::Verified { relative_path, size, sha256, offset, length, range_sha256 } => json!({
                "status": "verified", "relative_path": relative_path, "size": size,
                "sha256": sha256, "offset": offset, "length": length, "range_sha256": range_sha256
            }),
            InspectOutcome::Missing { relative_path } => json!({"status": "missing", "relative_path": relative_path}),
            InspectOutcome::Changed { relative_path, expected_size, actual_size, expected_sha256, actual_sha256 } => json!({
                "status": "changed", "relative_path": relative_path, "expected_size": expected_size,
                "actual_size": actual_size, "expected_sha256": expected_sha256, "actual_sha256": actual_sha256
            }),
        })
    }
}

#[cfg(target_os = "linux")]
pub fn run_dir_op(
    dir: &File,
    owner: (u32, u32),
    op: &Value,
    destination: &mut File,
    live: impl Fn() -> io::Result<()>,
) -> io::Result<Value> {
    let ctx = DirOp { dir, owner, op };
    match ctx.str("kind")? {
        "evidence_init" => {
            ctx.evidence_dir()?;
            Ok(json!({"status": "ready"}))
        }
        "evidence_stage" => ctx.stage(destination, live),
        "hash" => ctx.hash(live),
        "inspect" => ctx.inspect(destination, live),
        _ => Err(refused("INVALID_INPUT")),
    }
}

#[cfg(target_os = "linux")]
pub fn evidence_workspace_reply(
    task_id: &str,
    attempt_id: Option<&str>,
    base_root: &str,
    workspace_root: &str,
    init: impl FnOnce(&str, &str) -> io::Result<()>,
) -> Value {
    let root = format!("{}/{EVIDENCE_ROOT_NAME}", base_root.trim_end_matches('/'));
    match validate_evidence_target(task_id, attempt_id, Path::new(workspace_root), Path::new(&root), init) {
        Ok((task, aid, ())) => json!({
            "status": "available", "task_id": task, "attempt_id": aid,
            "evidence_dir": format!("{root}/{task}/{aid}/evidence"),
            "scratch_dir": format!("{root}/{task}/{aid}/scratch"),
            "outside_tracked_sources": true, "external_reference_supported": true, "capability_limit": Value::Null,
        }),
        Err(err) => json!({
            "status": "unavailable", "task_id": err.task_id, "attempt_id": err.attempt_id,
            "evidence_dir": Value::Null, "scratch_dir": Value::Null,
            "outside_tracked_sources": true, "external_reference_supported": true, "capability_limit": err.reason,
        }),
    }
}

pub fn detect_accidental_ticket_outputs(untracked_paths: &[&str]) -> Vec<Value> {
    const GUIDANCE: &str = "Keep ticket reports, screenshots, and logs in your attempt evidence_dir (outside tracked sources) or use attachment_add source.kind=\"report_text\".";
    let mut warnings = Vec::new();
    let mut bytes = 2usize;
    for path in untracked_paths.iter().copied().filter(|p| is_accidental_output(p)) {
        if warnings.len() >= MAX_WARNINGS {
            break;
        }
        let item = json!({"code": "ACCIDENTAL_TICKET_OUTPUT", "path": path, "guidance": GUIDANCE});
        let item_len = serde_json::to_vec(&item).map_or(usize::MAX, |v| v.len());
        let added = item_len.saturating_add(usize::from(!warnings.is_empty()));
        if bytes.saturating_add(added) > MAX_WARNINGS_BYTES {
            break;
        }
        bytes += added;
        warnings.push(item);
    }
    warnings
}

fn is_accidental_output(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    let ext = [".log", ".png", ".jpg", ".jpeg", ".webp", ".pdf"].iter().any(|e| base.ends_with(e));
    let pfx = ["tmp/", "artifacts/", "output/"].iter().any(|p| lower.starts_with(p)) || base.starts_with(".checklist-");
    ext || pfx || (base.ends_with(".md") && base.contains("report")) || lower.contains("evidence")
}
