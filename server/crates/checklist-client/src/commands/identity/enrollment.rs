use super::{BrokerBinding, Session};
use std::time::{Duration, Instant};

pub struct Enrollment {
    pub session: Session,
    pub expires_at: Instant,
    pub refresh_at: Instant,
    pub(super) issuer_id: String,
    pub(super) generation: String,
    pub(super) refresh: Option<String>,
    pub binding: BrokerBinding,
}

impl Enrollment {
    pub(super) fn new(
        session: Session,
        expires_in: u64,
        (issuer_id, generation, refresh): (String, String, String),
        binding: BrokerBinding,
    ) -> Self {
        let now = Instant::now();
        let ttl = Duration::from_secs(expires_in);
        let refresh_at = now + ttl - (ttl / 2).min(Duration::from_secs(60));
        Self {
            session,
            expires_at: now + ttl,
            refresh_at,
            issuer_id,
            generation,
            refresh: Some(refresh),
            binding,
        }
    }

    pub fn recipient_identity(&self) -> (&str, &str) {
        (&self.issuer_id, &self.generation)
    }
    pub fn has_refresh(&self) -> bool {
        self.refresh.is_some()
    }
}

#[cfg(test)]
#[test]
fn refresh_at_preserves_original_lead_window_for_resumed_enrollments() {
    let server = super::Server::new(
        "https://checklist.example.test",
        crate::transport::Trust::Platform,
    )
    .unwrap();
    let token = format!(
        "agent.access.{}.{}",
        uuid::Uuid::new_v4(),
        checklist_domain::identity::encode_secret(&[7_u8; 32]),
    );
    let session = server
        .session("https://checklist.example.test", &token)
        .unwrap();
    let binding: BrokerBinding = serde_json::from_value(serde_json::json!({
        "provider":"claude","native_installation":"host","conversation":"11111111-2222-4333-8444-555555555555",
        "subagent":null,"parent_session":null,"workspace_id":"w","root_ref":"r",
        "root_fingerprint":"ab".repeat(32),"binding_scope":"claude_container","roles":["worker"],"capabilities":["full"]
    })).unwrap();
    let mut enrolled = Enrollment::new(
        session,
        600,
        ("s1".into(), "1".into(), "r1".into()),
        binding,
    );
    assert_eq!(
        enrolled.expires_at.duration_since(enrolled.refresh_at),
        Duration::from_secs(60)
    );
    enrolled.refresh_at = Instant::now() - Duration::from_secs(1);
    enrolled.expires_at = Instant::now() + Duration::from_secs(30);
    let resumed = crate::commands::mcp::channel::SharedEnrollment::new(enrolled, None);
    assert!(!resumed.expired());
    assert!(resumed.refresh_due());
}
