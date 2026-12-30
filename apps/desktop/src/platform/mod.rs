#[cfg(windows)]
mod cng;
pub mod hooks;
pub mod lifecycle;
pub mod owner;
pub mod peer;
#[cfg(checklist_mac_bundle)]
pub(crate) mod key_store {
    pub(crate) use crate::auth::mac::Keys;
}
#[cfg(not(checklist_mac_bundle))]
pub mod key_store;
#[cfg(all(target_os = "macos", not(checklist_mac_bundle)))]
mod mac;
pub mod private;
#[cfg(not(checklist_mac_bundle))]
mod vault;

#[cfg(all(test, not(target_os = "linux"), not(checklist_mac_bundle)))]
fn test_envelope() -> checklist_domain::identity::Envelope {
    use checklist_domain::identity::{Digest, Envelope, encode_secret};
    use uuid::Uuid;
    Envelope {
        v: 1,
        purpose: "owner_command".into(),
        origin: "https://example.org".into(),
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
        issuer_id: "desktop".into(),
        issuer_generation: "1".into(),
        challenge_id: Uuid::new_v4(),
        challenge_nonce: encode_secret(&[8; 32]),
        expires_at: "2030-01-01T00:00:00Z".into(),
        method: "task_create".into(),
        project_id: Some("p".into()),
        command_id: Uuid::new_v4(),
        payload_sha256: Digest::hash(b"sample"),
    }
}
