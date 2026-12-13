use super::*;

impl Server {
    pub(super) async fn machine(&self) -> (Key, Credentials, BrokerBinding) {
        let key = Key::new();
        let target = key.target("fixture-3b-machine", KeyPurpose::MachineAttestation);
        let mut approval = machine_approval(Permission::Write);
        let mut binding = native_binding();
        binding.capabilities = checklist_api::triages::COMMANDS
            .iter()
            .copied()
            .chain([
                "triage_list",
                "group_membership",
                "task_bulk_edit",
                "task_bulk_undo",
            ])
            .map(str::to_owned)
            .collect();
        approval.workspaces[0].project_id = self.project.clone();
        approval.workspaces[0].capabilities = binding.capabilities.clone();
        let machine = self
            .fixture
            .enroll_machine_target(&key, target, approval)
            .await;
        (key, machine, binding)
    }

    pub(super) async fn enroll(
        &self,
        key: &Key,
        machine: &Credentials,
        binding: &BrokerBinding,
        conversation: &str,
    ) -> Credentials {
        let mut binding = binding.clone();
        binding.conversation = conversation.into();
        self.fixture.agent(key, machine, &binding).await
    }

    pub(super) async fn start_triage(&self, agent: &Credentials, name: &str) -> Value {
        data(
            self.response(
                "triage_orchestrate",
                json!({"name":name,"action":"start"}),
                Some(agent),
            )
            .await,
        )
    }
}
