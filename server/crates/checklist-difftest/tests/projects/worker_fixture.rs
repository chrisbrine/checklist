use super::*;

impl Server {
    pub(super) async fn worker_call(&self, method: &str, args: &Value) -> Value {
        let access = &self.worker.get().expect("broker fixture").access_token;
        let request = match method {
            "project_list" | "task_list" | "task_get" => self.read_as(method, args, access),
            "project_settings_get" => self.settings_query(args, access),
            "policy_preview" => self
                .client
                .post(format!("{}/v1/commands/{method}", self.base))
                .bearer_auth(access)
                .header("content-type", "application/json")
                .body(args.to_string()),
            _ => self.worker_command(method, args, access).await,
        };
        let response = request.send().await.unwrap();
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
    }

    async fn worker_command(
        &self,
        method: &str,
        args: &Value,
        access: &str,
    ) -> reqwest::RequestBuilder {
        let admission = self
            .fixture
            .service
            .mint(access, Audience::Agent)
            .await
            .unwrap();
        self.client
            .post(format!("{}/v1/commands/{method}", self.base))
            .bearer_auth(access)
            .header("content-type", "application/json")
            .header("checklist-command-id", admission.command_id.to_string())
            .header("checklist-command-admission", admission.proof())
            .body(args.to_string())
    }

    pub(super) async fn enroll_worker(&self, project: &str) {
        let key = Key::new();
        let target = key.target("fixture-3a-machine", KeyPurpose::MachineAttestation);
        let mut approval = machine_approval(Permission::Write);
        // No project_create: the shared 3A fixture and the frozen Swift app expect
        // this worker's create to be refused (CL-585 gates it by capability).
        let caps = [
            "project_edit",
            "project_icon_clear",
            "project_list",
            "status_create",
            "task_create",
            "task_list",
            "task_get",
            "settings_read",
            "policy_preview",
            "policy_propose",
            "policy_apply",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
        approval.workspaces[0].project_id = project.to_owned();
        approval.workspaces[0].capabilities = caps.clone();
        let machine = self
            .fixture
            .enroll_machine_target(&key, target, approval)
            .await;
        let mut binding = native_binding();
        binding.capabilities = caps;
        let worker = self.fixture.agent(&key, &machine, &binding).await;
        assert!(self.worker.set(worker).is_ok());
    }

    fn settings_query(&self, args: &Value, access: &str) -> reqwest::RequestBuilder {
        let mut url =
            reqwest::Url::parse(&format!("{}/v1/queries/project_settings_get", self.base)).unwrap();
        url.query_pairs_mut()
            .extend_pairs(args.as_object().unwrap().iter().map(|(field, value)| {
                let text = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                (field, text)
            }));
        self.client.get(url).bearer_auth(access)
    }
}
