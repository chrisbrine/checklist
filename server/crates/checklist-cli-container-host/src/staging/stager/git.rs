//! Prepare a Git capture from the pinned container and host workspace.

use super::{File, Instant, Stager, budget_ms, check_host, helper, host_path, io, refused};
use std::os::unix::fs::MetadataExt;

impl Stager {
    pub(super) fn git_request(
        &self,
        paths: &[String],
        deadline: Instant,
    ) -> io::Result<(helper::SourceRequest, File)> {
        if !self.git_capture {
            return Err(refused("FILE_ACCESS_REQUIRED"));
        }
        check_host()?;
        let contained = self.open_workspace()?;
        let (path, host) =
            host_path::resolve(&self.container, &self.workspace, &contained, self.identity)?;
        check_owner(&host, self.user.0)?;
        let request = helper::SourceRequest {
            user: self.user,
            workspace_path: path,
            pin: self.identity,
            additional_paths: paths.to_vec(),
            budget_ms: budget_ms(deadline),
        };
        Ok((request, host))
    }
}

pub(super) fn check_owner(root: &File, provider_uid: u32) -> io::Result<()> {
    if root.metadata()?.uid() != provider_uid {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    Ok(())
}
