use serde_json::{Map, Value, json};

#[derive(Debug)]
pub struct FileScopeFailure {
    pub code: &'static str,
    pub message: &'static str,
    pub details: Value,
}

impl FileScopeFailure {
    pub fn reply(self, id: &Value) -> Value {
        crate::mcp::tool_error_details(id.clone(), self.code, self.message, self.details, None)
    }

    pub(super) fn refused(reason: &str, message: &'static str, next_step: &str) -> Self {
        Self {
            code: "FILE_ACCESS_REQUIRED",
            message,
            details: json!({"reason": reason, "next_step": next_step}),
        }
    }

    pub(super) fn binding() -> Self {
        Self::refused(
            "binding_unavailable",
            "The admission did not supply the required file scope binding or frozen scopes.",
            "Reconnect to Checklist and request a fresh admission.",
        )
    }

    pub(super) fn timeout() -> Self {
        Self::refused(
            "verification_timed_out",
            "File scope verification timed out.",
            "Retry with fewer paths or check workspace availability.",
        )
    }

    pub(super) fn verification() -> Self {
        Self::refused(
            "verification_failed",
            "The broker could not verify the requested files.",
            "Check path access, symlinks and mounts in the approved workspace, then retry.",
        )
    }

    // Only translate known broker codes. An OS error can include a private host path.
    pub(super) fn local(code: &str) -> Self {
        match code {
            "FILE_SCOPE_STORAGE_UNAVAILABLE" => Self::refused(
                "storage_identity_unavailable",
                "The broker could not identify the workspace filesystem.",
                "Check filesystem identity support on the broker host.",
            ),
            "FILE_SCOPE_CASE_UNVERIFIED" => Self::refused(
                "path_case_unverified",
                "The broker could not verify case-sensitive path names.",
                "Reserve an existing directory on a case-sensitive filesystem.",
            ),
            "FILE_SCOPE_OUTSIDE_WORKSPACE" => Self::refused(
                "path_outside_workspace",
                "A requested path is outside the verified workspace.",
                "Use a project-relative path, a path inside the approved container/workspace root, or a Checklist-returned canonical path for this workspace.",
            ),
            "FILE_SCOPE_INVALID_PATH" => Self::refused(
                "invalid_scope_path",
                "A requested path contains an invalid segment.",
                "Remove empty, dot and parent directory segments before retrying.",
            ),
            "ROOT_MISMATCH" => Self::refused(
                "workspace_root_mismatch",
                "The workspace root no longer matches its approval.",
                "Reconnect from the approved workspace and verify its root with the owner.",
            ),
            "CODEX_WORKSPACE_MISMATCH"
            | "CODEX_ROLLOUT_MISSING"
            | "CODEX_ROLLOUT_UNPROVEN"
            | "AMBIGUOUS_SESSION"
            | "TRANSCRIPT_LIMIT"
            | "UNKNOWN_PROCESS" => Self::refused(
                "provider_thread_binding_changed",
                "The broker could not confirm the original provider thread.",
                "Reconnect from the original thread in the approved workspace.",
            ),
            "SOURCE_SIGNER_ROTATING" => Self::refused(
                "machine_credential_rotation_in_flight",
                "Machine credentials are rotating.",
                "Retry when credential rotation has finished.",
            ),
            "SOURCE_SIGNER_CREDENTIALS_MISSING" => Self::refused(
                "machine_credentials_missing",
                "The broker lacks machine signing credentials.",
                "Ask the owner to restore the broker's signing credentials.",
            ),
            "FILE_SCOPE_TIMEOUT" => Self::timeout(),
            _ => Self::verification(),
        }
    }
}

pub(super) fn project_id(arguments: &Map<String, Value>) -> Result<&str, FileScopeFailure> {
    arguments
        .get("project_id")
        .and_then(Value::as_str)
        .filter(|value| checklist_domain::identity::identifier_valid(value))
        .ok_or_else(|| FileScopeFailure {
            code: "INVALID_INPUT",
            message: "A valid project_id is required for file reservations.",
            details: serde_json::json!({"field":"project_id"}),
        })
}

pub fn preflight(
    method: &str,
    arguments: &Map<String, Value>,
    source_present: bool,
    bound_project: Option<&str>,
    has_requests: bool,
) -> Result<(), FileScopeFailure> {
    if !has_requests && method != "batch_claim" {
        return Ok(());
    }
    let project = project_id(arguments)?;
    if !has_requests {
        return Ok(());
    }
    if !source_present {
        return Err(FileScopeFailure::refused(
            "workspace_not_bound",
            "This session has no verified workspace for file reservations.",
            "Omit file_scopes for a ticket-only claim, run from an approved workspace for this project, or ask the owner to approve this workspace.",
        ));
    }
    if bound_project.is_some_and(|bound| bound != project) {
        return Err(FileScopeFailure::refused(
            "workspace_project_mismatch",
            "The verified workspace belongs to a different project.",
            "Run from an approved workspace for this ticket's project to reserve files, or omit file_scopes for a ticket-only claim.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outside_workspace_failure_guides_caller_without_leaking_host_paths() {
        let failure = FileScopeFailure::local("FILE_SCOPE_OUTSIDE_WORKSPACE");
        assert_eq!(failure.code, "FILE_ACCESS_REQUIRED");
        assert_eq!(failure.details["reason"], "path_outside_workspace");
        let next = failure.details["next_step"].as_str().unwrap();
        assert!(next.contains("project-relative"), "{next}");
        assert!(next.contains("container/workspace"), "{next}");
        assert!(next.contains("canonical path"), "{next}");
        let reply = failure.reply(&json!(1)).to_string();
        assert!(!reply.contains("/srv"), "{reply}");
        assert!(!reply.contains("/workspaces"), "{reply}");
    }

    #[test]
    fn broker_errors_never_expose_private_host_paths() {
        let invalid = FileScopeFailure::local("FILE_SCOPE_INVALID_PATH");
        assert_eq!(invalid.code, "FILE_ACCESS_REQUIRED");
        assert_eq!(invalid.details["reason"], "invalid_scope_path");
        let leaked = FileScopeFailure::local(
            "openat2 failed at /srv/ai/workspaces/darklord/secret: Permission denied",
        );
        assert_eq!(leaked.code, "FILE_ACCESS_REQUIRED");
        assert_eq!(leaked.details["reason"], "verification_failed");
        let reply = leaked.reply(&json!(2)).to_string();
        assert!(!reply.contains("/srv/ai/workspaces/darklord"), "{reply}");
        assert!(!reply.contains("secret"), "{reply}");
    }
}
