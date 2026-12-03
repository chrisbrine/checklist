#[path = "core.rs"]
mod core;
pub use self::core::*;

use checklist_domain::identity::BrokerBinding;
use checklist_store_identity::Credentials;
use checklist_store_runtime::identity::AgentEnroll;
use uuid::Uuid;

impl Fixture {
    pub async fn agent(
        &self,
        machine_key: &Key,
        machine: &Credentials,
        binding: &BrokerBinding,
    ) -> Credentials {
        let challenge = self
            .service
            .agent_challenge(&machine.access_token, binding)
            .await
            .expect("attestation challenge");
        let mut envelope = challenge.envelope;
        envelope.command_id = Uuid::new_v4();
        self.service
            .enroll_agent(
                &machine.access_token,
                AgentEnroll {
                    challenge_id: envelope.challenge_id,
                    command_id: envelope.command_id,
                    binding: binding.clone(),
                    signature: machine_key.sign(&envelope),
                },
            )
            .await
            .expect("attested agent enrollment")
    }
}
