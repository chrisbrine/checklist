use super::{Machine, read_reply, with_json};
use crate::commands::{ContainerWorkspace, Error, RouteConflictReport};
use serde_json::{Value, json};

impl Machine {
    pub async fn container_workspace(&self, request: &ContainerWorkspace) -> Result<Value, Error> {
        let path = &["v1", "auth", "container-workspaces"];
        read_reply(with_json(self.post(path)?, &json!(request))?).await
    }

    /// CL-626: keep one owner notice for a directory that providers route apart.
    pub async fn report_route_conflict(
        &self,
        report: &RouteConflictReport,
    ) -> Result<Value, Error> {
        let path = &["v1", "auth", "container-route-conflicts"];
        read_reply(with_json(self.post(path)?, &json!(report))?).await
    }
}
