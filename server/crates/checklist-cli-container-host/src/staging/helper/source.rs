//! The source job: the helper captures a Git workspace as the provider's user with the
//! native capture (`checklist-cli-capture`), host Git under Landlock. Root reads no
//! repository data and runs no Git: it gives the helper the host path and the (device,
//! inode) pin that it proved, and it reads back only the helper's bounded report.

use super::{Job, Report, access, budget, credentials_match, exchange, refused};
use checklist_cli_capture::{BoundWorkspace, CapturedSource, stage_into};
use checklist_client::commands::mcp::channel::StagedFile;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Seek},
    path::Path,
    sync::{Arc, LazyLock},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// One source capture at a time on the whole host: each one holds an archive of up to
/// 1 GiB in `/tmp` (RAM) and a Git process.
static CAPTURE: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));

pub(crate) fn reserve_source() -> io::Result<OwnedSemaphorePermit> {
    Arc::clone(&CAPTURE)
        .try_acquire_owned()
        .map_err(|_| refused("SOURCE_CAPTURE_IN_PROGRESS"))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceRequest {
    pub(crate) user: (u32, u32),
    /// The workspace's host path, which root opened without symlinks.
    pub(crate) workspace_path: String,
    /// The admitted (device, inode) of the workspace root.
    pub(crate) pin: (u64, u64),
    pub(crate) additional_paths: Vec<String>,
    pub(crate) budget_ms: u64,
}

/// Run the helper for `request` and give back the rewound archive and its report. A
/// second capture is busy until the owner closes the archive.
pub(crate) fn invoke_source(
    request: SourceRequest,
    reservation: OwnedSemaphorePermit,
) -> io::Result<(StagedFile, CapturedSource)> {
    let (report, mut output) = exchange(&Job::Source(request), None, reservation)?;
    let Report::Captured(capture) = report else {
        return Err(access());
    };
    let reported = serde_json::to_value(&capture).map_err(|_| access())?["bytes"].as_u64();
    if reported != Some(output.metadata()?.len()) {
        return Err(access());
    }
    output.rewind()?;
    Ok((output, *capture))
}

/// The helper side, after the drop to `request.user`: open the pinned host path and
/// capture into `output`.
pub(super) fn capture(
    request: &SourceRequest,
    ids: [(u32, u32); 3],
    output: &mut File,
) -> io::Result<CapturedSource> {
    credentials_match(request.user, ids)?;
    let live = budget(request.budget_ms.min(super::SOURCE_BUDGET_MS));
    let path = Path::new(&request.workspace_path);
    let workspace = BoundWorkspace::from_pinned_root(path, request.pin)?;
    stage_into(&workspace, &request.additional_paths, output, live)
}

#[cfg(test)]
mod tests;
