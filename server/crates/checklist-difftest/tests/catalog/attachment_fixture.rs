use crate::assembly::{Assembly, binding};
use checklist_store_identity::Credentials;

pub(super) const EVIDENCE_TOOLS: &[&str] = &["attachment_read", "attachment_read_release"];

pub(super) async fn evidence_caller(label: &str, role: &str) -> (Assembly, Credentials) {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(EVIDENCE_TOOLS).await;
    let mut attested = binding(
        if role == "combined" { "worker" } else { role },
        &format!("storage-{label}"),
        EVIDENCE_TOOLS,
    );
    if role == "combined" {
        attested.roles = ["worker".to_owned(), "reviewer".to_owned()]
            .into_iter()
            .collect();
    }
    let caller = server.enroll(&machine, &key, &attested).await;
    (server, caller)
}
