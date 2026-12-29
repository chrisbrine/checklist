use checklist_cli_native_proof::macos::signature::{
    verified_hardened_path_time, verified_pid_and_path_hash, verify_hardened_audit_token,
};
use std::path::Path;

pub(super) fn hash(pid: i32, path: &Path) -> Option<[u8; 20]> {
    const POLICY: &str = r#"anchor apple generic and identifier "org.checklist.app.cli" and certificate leaf[subject.OU] = "M97PTQ2G59""#;
    verified_pid_and_path_hash(pid, path, POLICY)
}

/// The Developer ID clauses shared by the app and its nested CLI: the Apple anchor,
/// the Developer ID certificate fields, the team, and no debug or injection entitlements.
macro_rules! developer_id {
    () => {
        " and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"M97PTQ2G59\" and !(entitlement[\"com.apple.security.get-task-allow\"] exists) and !(entitlement[\"com.apple.security.cs.disable-library-validation\"] exists) and !(entitlement[\"com.apple.security.cs.allow-dyld-environment-variables\"] exists) and !(entitlement[\"com.apple.security.cs.disable-executable-page-protection\"] exists) and !(entitlement[\"com.apple.security.cs.allow-unsigned-executable-memory\"] exists)"
    };
}

pub(super) fn app_signer(audit: &[u32; 8]) -> Option<()> {
    const POLICY: &str = concat!("identifier \"org.checklist.app\"", developer_id!());
    verify_hardened_audit_token(audit, POLICY)
}

/// Validate a protected on-disk copy of the nested CLI against the Developer ID
/// requirement on every architecture, with Hardened Runtime. Return its signed
/// time (seconds since 2001), which only the signer can set.
pub(super) fn signed_cli(path: &Path) -> Option<f64> {
    const POLICY: &str = concat!("identifier \"org.checklist.app.cli\"", developer_id!());
    verified_hardened_path_time(path, POLICY)
}
