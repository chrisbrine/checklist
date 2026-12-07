use super::{BrokerBinding, Digest, InvalidIdentity};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationProofTarget {
    pub worker_generation: Uuid,
    pub channel_pin: Digest,
    pub native_target: Digest,
    pub delivery_attempt: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_uuid: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_location: Option<SignedConversationLocation>,
}

impl ConversationProofTarget {
    pub fn with_signed_location(
        mut self,
        app_cdhash: [u8; 20],
        (device, inode): (u64, u64),
    ) -> Self {
        self.signed_location = Some(SignedConversationLocation {
            app_cdhash: app_cdhash
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            workspace_device: device.to_string(),
            workspace_inode: inode.to_string(),
        });
        self
    }
}

/// The machine signs these live observations as part of the proof target.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignedConversationLocation {
    pub app_cdhash: String,
    // Decimal strings preserve full dev_t and inode precision in canonical JSON.
    pub workspace_device: String,
    pub workspace_inode: String,
}

impl SignedConversationLocation {
    pub(super) fn validate(&self, binding: &BrokerBinding) -> Result<(), InvalidIdentity> {
        if self.app_cdhash.len() != 40
            || !self
                .app_cdhash
                .bytes()
                .all(|b| b"0123456789abcdef".contains(&b))
            || !canonical_u64(&self.workspace_device, 0)
            || !canonical_u64(&self.workspace_inode, 1)
        {
            return Err(InvalidIdentity);
        }
        let fingerprint = Digest::canonical(&(
            "checklist-cli-workspace-v1",
            &binding.root_ref,
            &self.workspace_device,
            &self.workspace_inode,
        ))?;
        if fingerprint != binding.root_fingerprint {
            return Err(InvalidIdentity);
        }
        Ok(())
    }
}

fn canonical_u64(value: &str, minimum: u64) -> bool {
    value
        .parse::<u64>()
        .is_ok_and(|number| number >= minimum && number.to_string() == value)
}
