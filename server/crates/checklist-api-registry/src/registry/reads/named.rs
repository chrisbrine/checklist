use super::super::Registry;
use checklist_store_core::Error;
use checklist_store_projects::{Read, ReadError};
use checklist_store_runtime::identity::{
    ActivityAuthority, CommunicationProjection, CommunicationRead,
};
use serde_json::{Value, json};

impl Registry {
    pub(in crate::registry) async fn read_named(
        &self,
        access: &str,
        method: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        super::validation::validate(method, args)?;
        let identity = &self.0.config.identity;
        let project = args["project_id"].as_str();
        match method {
            "delivery_host_status" => return identity.delivery_host_status(access, args).await,
            "agent_resolve" => return self.disabled_assistant_resolve(access, args).await,
            "diagnostics_summary" => {
                return identity
                    .compatibility_read(access, project, "diagnostics_summary", args)
                    .await;
            }
            "source_execution_get" => {
                return identity
                    .compatibility_read(access, project, "source_execution_get", args)
                    .await;
            }
            _ => {}
        }
        if let Some(value) = self.read_workflow(access, method, args).await? {
            return Ok(value);
        }
        if let Some(value) = self.read_media(access, method, args).await? {
            return Ok(value);
        }
        if let Some(value) = self.read_records(access, method, args).await? {
            return Ok(value);
        }
        self.read_project(access, method, args).await
    }

    async fn disabled_assistant_resolve(
        &self,
        access: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        use checklist_domain::identity::Permission;
        use checklist_store_runtime::identity::AgentAction;
        let project = args["project_id"].as_str().ok_or(Error::InvalidInput)?;
        if args.get("name").is_some() == args.get("agent_profile_id").is_some() {
            return Err(Error::InvalidInput.into());
        }
        let actions = ["worker"].map(|role| AgentAction {
            method: "agent_resolve",
            capability: "message_send",
            role,
            permission: Permission::Write,
        });
        self.0
            .config
            .identity
            .agent_project_action(access, project, &actions)
            .await?;
        Ok(json!({"state":"not_found","candidates":[]}))
    }

    async fn read_workflow(
        &self,
        access: &str,
        method: &str,
        args: &Value,
    ) -> Result<Option<Value>, ReadError> {
        let project = args["project_id"].as_str();
        let identity = &self.0.config.identity;
        if method == "storage_status" {
            return Ok(Some(self.0.backups.storage_status(access).await?));
        }
        if matches!(method, "policy_preview" | "session_list") {
            return self
                .read_compatibility(access, method, args)
                .await
                .map(Some);
        }
        if let Some(method) = [
            "task_context",
            "review_context",
            "review_prepare",
            "review_request_get",
            "batch_list",
            "batch_get",
            "review_batch_inputs",
        ]
        .into_iter()
        .find(|name| *name == method)
        {
            return identity
                .workflow_read(access, project, method, args)
                .await
                .map(Some);
        }
        if method == "project_settings_get" {
            let project = project.ok_or(Error::InvalidInput)?;
            let data =
                checklist_store_runtime::owner_settings_slice::read(identity, access, project)
                    .await?;
            return data.projection_at(args["revision"].as_i64()).map(Some);
        }
        Ok(None)
    }

    async fn read_compatibility(
        &self,
        access: &str,
        method: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let project = args["project_id"].as_str();
        let scoped = || project.ok_or(Error::InvalidInput);
        let allowed: &[&str] = if method == "policy_preview" {
            &["project_id", "policy", "mode", "expected_revision"]
        } else {
            &["project_id", "task_id", "include_ended", "cursor", "limit"]
        };
        let fields = args.as_object().ok_or(Error::InvalidInput)?;
        if let Some(field) = fields
            .keys()
            .find(|field| !allowed.contains(&field.as_str()))
        {
            return Err(ReadError::Rule("INVALID_INPUT", json!({"field": field})));
        }
        if !checklist_domain::identity::identifier_valid(scoped()?) {
            return Err(Error::InvalidInput.into());
        }
        let identity = &self.0.config.identity;
        if method == "policy_preview" {
            identity.policy_preview(access, scoped()?, args).await
        } else {
            identity
                .session_list(access, scoped()?, args, &self.0.cursor)
                .await
        }
    }

    async fn read_media(
        &self,
        access: &str,
        method: &str,
        args: &Value,
    ) -> Result<Option<Value>, ReadError> {
        let scoped = || {
            let project = args["project_id"].as_str().ok_or(Error::InvalidInput)?;
            let mut fields = args.as_object().ok_or(Error::InvalidInput)?.clone();
            fields.remove("project_id");
            Ok::<_, Error>((project, Value::Object(fields)))
        };
        if let Some(method) = checklist_store_media_authoring::METHODS
            .iter()
            .find(|m| m.read() && m.name() == method)
        {
            let (project, fields) = scoped()?;
            return Ok(Some(
                self.0
                    .config
                    .identity
                    .read_media(access, *method, project, &fields)
                    .await
                    .map_err(super::super::commands::media_error)?
                    .data,
            ));
        }
        if let Some(method) = checklist_store_media_intake::METHODS
            .iter()
            .find(|m| m.name() == method && m.name() == "media_intake_get")
        {
            let (project, fields) = scoped()?;
            return Ok(Some(
                self.0
                    .intake
                    .read(access, *method, project, &fields)
                    .await
                    .map_err(super::super::commands::media_error)?
                    .data,
            ));
        }
        if let Some(method) = checklist_store_media_decisions::METHODS
            .iter()
            .find(|m| m.read() && m.name() == method)
        {
            let (project, fields) = scoped()?;
            return self
                .0
                .decisions
                .read(access, *method, project, &fields)
                .await
                .map(Some)
                .map_err(super::super::commands::media_error);
        }
        Ok(None)
    }

    async fn read_records(
        &self,
        access: &str,
        method: &str,
        args: &Value,
    ) -> Result<Option<Value>, ReadError> {
        let project = args["project_id"].as_str();
        if let Some(data) = self.read_work_activity(access, method, args).await? {
            return Ok(Some(data));
        }
        if let Some(method) = checklist_api::backup_records::OWNER_QUERIES
            .iter()
            .find(|m| m.name() == method)
        {
            return Ok(Some(
                checklist_api::backup_records::read(&self.0.backups, access, project, *method)
                    .await?,
            ));
        }
        if let Some(method) = checklist_api::retention_records::QUERIES
            .iter()
            .find(|m| m.name() == method)
        {
            let mut fields = args.as_object().cloned().ok_or(Error::InvalidInput)?;
            fields.remove("project_id");
            return checklist_api::retention_records::read(
                &self.0.retention,
                access,
                project.ok_or(Error::InvalidInput)?,
                *method,
                &Value::Object(fields),
            )
            .await
            .map(Some)
            .map_err(|error| ReadError::Rule(error.code(), error.details()));
        }
        if method == "import_receipt_get" {
            let mut fields = args.as_object().cloned().ok_or(Error::InvalidInput)?;
            fields.remove("project_id");
            return Ok(Some(
                checklist_api::project_transfer::receipt(
                    &self.0.transfer,
                    access,
                    project.ok_or(Error::InvalidInput)?,
                    &Value::Object(fields),
                )
                .await?,
            ));
        }
        Ok(None)
    }

    async fn read_work_activity(
        &self,
        access: &str,
        method: &str,
        args: &Value,
    ) -> Result<Option<Value>, ReadError> {
        let project = args["project_id"].as_str();
        let scoped = || project.ok_or(Error::InvalidInput);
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
            let query = CommunicationRead::Deliveries {
                project: scoped()?,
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
            return Ok(Some(data));
        }
        Ok(None)
    }

    async fn read_project(
        &self,
        access: &str,
        method: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let project = args["project_id"].as_str();
        let task = || {
            args["task_id"]
                .as_str()
                .or_else(|| args["key"].as_str())
                .ok_or(Error::InvalidInput)
        };
        let read = match method {
            "project_list" => Read::Projects,
            "project_resolve" => Read::Resolve,
            "task_list" => Read::Tickets(project),
            "task_get" => Read::Ticket(project.ok_or(Error::InvalidInput)?, task()?),
            "attachment_list" => Read::Attachments(project.ok_or(Error::InvalidInput)?, task()?),
            "epic_list" => Read::Epics(project.ok_or(Error::InvalidInput)?),
            "triage_list" => Read::Triages(project.ok_or(Error::InvalidInput)?),
            "policy_get" => Read::Policy(project.ok_or(Error::InvalidInput)?),
            "taxonomy_get" => Read::Taxonomy(project.ok_or(Error::InvalidInput)?),
            "relation_list" => Read::Relations(project.ok_or(Error::InvalidInput)?, task().ok()),
            _ => return Err(Error::NotFound.into()),
        };
        let mut query = args.clone();
        if let Some(fields) = query.as_object_mut() {
            fields.remove("project_id");
            if matches!(method, "task_get" | "attachment_list") {
                fields.remove("task_id");
                fields.remove("key");
            }
        }
        Ok(self
            .0
            .config
            .identity
            .read_project_resource(access, read, &query)
            .await?
            .data)
    }
}
