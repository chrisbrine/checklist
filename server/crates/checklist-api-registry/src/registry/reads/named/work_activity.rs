//! Agent work-queue, change-feed, work-health, and message-delivery reads.

use super::super::super::Registry;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{
    ActivityAuthority, CommunicationProjection, CommunicationRead,
};
use serde_json::Value;

impl Registry {
    pub(super) async fn read_work_activity(
        &self,
        access: &str,
        method: &str,
        args: &Value,
    ) -> Result<Option<Value>, ReadError> {
        if let Some(data) = self.read_agent_feed(access, method, args).await? {
            return Ok(Some(data));
        }
        let scoped = || args["project_id"].as_str().ok_or(Error::InvalidInput);
        if method == "work_health_get" {
            let auth = ActivityAuthority::new(self.0.config.identity.clone(), access)?;
            let task = args["task_id"].as_str().ok_or(Error::InvalidInput)?;
            return Ok(Some(
                checklist_store_runtime::activity::health_get(
                    &self.0.config.store,
                    &auth,
                    &checklist_store_runtime::production::Health,
                    scoped()?,
                    task,
                )
                .await?
                .data,
            ));
        }
        if method == "message_delivery_list" {
            return self
                .read_message_deliveries(access, scoped()?, args)
                .await
                .map(Some);
        }
        Ok(None)
    }

    async fn read_agent_feed(
        &self,
        access: &str,
        method: &str,
        args: &Value,
    ) -> Result<Option<Value>, ReadError> {
        if method == "my_work" {
            return Ok(Some(
                self.0
                    .config
                    .identity
                    .my_work(access, args, &self.0.config.cursor_key)
                    .await?,
            ));
        }
        if method != "changes_list" {
            return Ok(None);
        }
        let auth = ActivityAuthority::new(self.0.config.identity.clone(), access)?;
        let query = checklist_store_activity_service::activity::ChangesQuery {
            project: args["project_id"].as_str(),
            task: args["task_id"].as_str(),
            triage: args["triage_id"].as_str(),
            scope: args["scope"].as_str(),
            cursor: args["cursor"].as_str(),
            limit: args["limit"].as_i64(),
        };
        Ok(Some(
            self.0
                .config
                .store
                .activity_changes(&auth, &self.0.cursor, query)
                .await?,
        ))
    }

    async fn read_message_deliveries(
        &self,
        access: &str,
        project: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let query = CommunicationRead::Deliveries {
            project,
            message: args["message_id"].as_str().ok_or(Error::InvalidInput)?,
            task: args["task_id"].as_str(),
            triage: args["triage_id"].as_str(),
        };
        let CommunicationProjection::Json(data) = self
            .0
            .config
            .identity
            .communication_read(access, query)
            .await?
        else {
            return Err(Error::Conflict.into());
        };
        Ok(data)
    }
}
