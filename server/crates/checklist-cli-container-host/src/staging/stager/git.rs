//! Prepare a Git capture from the pinned container and host workspace.

use super::{File, Instant, StagedFile, Stager, Value, budget_ms, check_host, helper, host_path, io, refused};
use checklist_cli_capture::evidence_ops::check_source_selection_limits;
use std::os::unix::fs::MetadataExt;

impl Stager {
    pub(super) fn run_git_stage(
        &self,
        include_paths: &[String],
        additional_paths: &[String],
        deadline: Instant,
    ) -> io::Result<(StagedFile, Value)> {
        let reservation = helper::reserve_source()?;
        let _staging = self.begin()?;
        let (request, host) = self.git_request(include_paths, additional_paths, deadline)?;
        let (file, capture) = helper::invoke_source(request, reservation)?;
        self.check_user()?;
        self.open_workspace()?;
        check_owner(&host, self.user.0)?;
        self.check_thread()?;
        Ok((file, serde_json::to_value(capture).map_err(io::Error::other)?))
    }

    fn git_request(
        &self,
        include_paths: &[String],
        additional_paths: &[String],
        deadline: Instant,
    ) -> io::Result<(helper::SourceRequest, File)> {
        if !self.git_capture { return Err(refused("FILE_ACCESS_REQUIRED")); }
        let contained = self.open_workspace()?;
        let include_paths = check_source_selection_limits(include_paths, additional_paths)?;
        check_host()?;
        let (path, host) = host_path::resolve(&self.container, &self.workspace, &contained, self.identity)?;
        check_owner(&host, self.user.0)?;
        let request = helper::SourceRequest {
            user: self.user, workspace_path: path, pin: self.identity,
            include_paths, additional_paths: additional_paths.to_vec(),
            budget_ms: budget_ms(deadline),
        };
        Ok((request, host))
    }
}

pub(super) fn check_owner(root: &File, provider_uid: u32) -> io::Result<()> {
    if root.metadata()?.uid() != provider_uid { return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")); }
    Ok(())
}
