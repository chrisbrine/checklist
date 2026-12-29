//! The source job: capture a Git workspace as the provider user via Landlock host Git.

use super::{
    Job, Report, access, budget, check_source_selection_limits, credentials_match, exchange, refused,
};
use checklist_cli_capture::{BoundWorkspace, CaptureSelection, CapturedSource, stage_into};
use checklist_client::commands::mcp::channel::StagedFile;
use serde::{Deserialize, Serialize};
use std::{fs::File, io::{self, Seek}, path::Path, sync::{Arc, LazyLock}};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

static CAPTURE: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));
#[cfg(test)]
pub(crate) static SOURCE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn reserve_source() -> io::Result<OwnedSemaphorePermit> {
    Arc::clone(&CAPTURE).try_acquire_owned().map_err(|_| refused("SOURCE_CAPTURE_IN_PROGRESS"))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceRequest {
    pub(crate) user: (u32, u32),
    pub(crate) workspace_path: String,
    pub(crate) pin: (u64, u64),
    #[serde(default)]
    pub(crate) include_paths: Vec<String>,
    pub(crate) additional_paths: Vec<String>,
    pub(crate) budget_ms: u64,
}

pub(crate) fn invoke_source(mut request: SourceRequest, reservation: OwnedSemaphorePermit) -> io::Result<(StagedFile, CapturedSource)> {
    request.include_paths =
        check_source_selection_limits(&request.include_paths, &request.additional_paths)?;
    let (report, mut output) = exchange(&Job::Source(request), None, reservation)?;
    let Report::Captured(capture) = report else { return Err(access()); };
    let reported = serde_json::to_value(&capture).map_err(|_| access())?["bytes"].as_u64();
    if reported != Some(output.metadata()?.len()) { return Err(access()); }
    output.rewind()?;
    Ok((output, *capture))
}

pub(super) fn capture(request: &SourceRequest, ids: [(u32, u32); 3], output: &mut File) -> io::Result<CapturedSource> {
    credentials_match(request.user, ids)?;
    let live = budget(request.budget_ms.min(super::SOURCE_BUDGET_MS));
    let workspace = BoundWorkspace::from_pinned_root(Path::new(&request.workspace_path), request.pin)?;
    let selection = CaptureSelection { include_paths: &request.include_paths, additional_paths: &request.additional_paths };
    stage_into(&workspace, selection, output, live)
}

#[cfg(test)]
mod tests;
