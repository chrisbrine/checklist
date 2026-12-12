use super::*;
use checklist_domain::authority::VerifiedFiles;

impl Preparation {
    pub fn method(&self) -> &'static str {
        self.method
    }
    pub fn project(&self) -> &str {
        &self.project
    }
    pub fn args(&self) -> &Value {
        &self.args
    }
    pub fn archives(&self) -> &review::Archives {
        &self.archives
    }

    pub fn with_archives(mut self, archives: review::Archives) -> Self {
        self.archives = archives;
        self
    }
    pub fn for_method(method: &'static str, project: &str, args: &Value) -> Self {
        Self {
            method,
            project: project.into(),
            args: args.clone(),
            archives: review::Archives::default(),
            resolution_rule: None,
            prepared: Mutex::new(None),
            files: Verification::default(),
        }
    }
    pub fn with_file_scopes(mut self, files: Verification) -> Self {
        self.files = files;
        self
    }

    pub fn files(&self) -> Option<&VerifiedFiles> {
        self.files.files.first().and_then(Option::as_ref)
    }

    pub fn batch_files(&self) -> Vec<Option<&VerifiedFiles>> {
        self.files.files.iter().map(Option::as_ref).collect()
    }
    // Preserve authorization, replay and validation precedence. Only enrich an
    // existing proof refusal after the normal command checks have rejected it.
    pub fn refusal_details(&self, code: &str, details: Value) -> Value {
        if code != "FILE_ACCESS_REQUIRED" {
            return details;
        }
        if !details.as_object().is_some_and(|value| value.is_empty())
            && details["reason"] != "file_scope_proof_required"
        {
            return details;
        }
        let reason = self.files.refusal.unwrap_or("file_scope_proof_required");
        let next = match reason {
            "workspace_project_mismatch" => {
                "Run from an approved workspace for this ticket's project to reserve files, or omit file_scopes for a ticket-only claim."
            }
            "file_scope_proof_expired" => {
                "Retry immediately with a fresh broker admission and proof."
            }
            _ => "Request a fresh proof from the broker in the approved workspace.",
        };
        serde_json::json!({"reason":reason, "next_step":next})
    }

    pub fn with_resolution_rule(mut self, code: &'static str, details: Value) -> Self {
        self.resolution_rule = Some((code, details));
        self
    }
}
