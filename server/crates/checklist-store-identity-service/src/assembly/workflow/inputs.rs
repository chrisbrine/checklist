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

    /// The command arguments, once each one [`required_arguments`] names is given.
    pub(super) fn required_args(&self) -> Result<&Value, ReadError> {
        checklist_store_projects::require_arguments(&self.args, required_arguments(self.method))?;
        Ok(&self.args)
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

    pub fn take(&self) -> Result<Result<Prepared, ReadError>, Error> {
        self.prepared
            .lock()
            .map_err(|_| Error::Conflict)?
            .take()
            .ok_or(Error::Conflict)
    }
}

/// The arguments each review, batch, Triage or handoff withdrawal command needs.
/// `discover` checks them before the store loads the record that names the
/// ticket or Triage, so a call without one is refused as input rather than by
/// that lookup.
const REQUIRED_ARGUMENTS: &[(&[&str], &[&str])] = &[
    (
        &["work_handoff"],
        &["action", "offer_id", "expected_revision", "reason"],
    ),
    (
        &["work_submit"],
        &["attempt_id", "claim_token", "evidence_manifest"],
    ),
    (
        &["review_record", "review_draft_save"],
        &[
            "attempt_id",
            "claim_token",
            "review_request_id",
            "target_manifest_id",
            "gate",
            "verdict",
        ],
    ),
    (
        &["review_evidence_add"],
        &["attempt_id", "claim_token", "title", "body"],
    ),
    (
        &["finding_waive"],
        &["finding_id", "expected_revision", "reason"],
    ),
    (
        &["finding_severity_set"],
        &["finding_id", "expected_revision", "reason", "severity"],
    ),
    (&["release_set_complete"], &["release_set"]),
    (
        &["review_request"],
        &["task_id", "expected_revision", "target_manifest_id", "gate"],
    ),
    (&["batch_claim"], &["policy_revision"]),
    (&["batch_discard"], &["expected_revision", "reason"]),
    (&["batch_release"], &["members", "reason"]),
    (&["batch_submit", "batch_review_record"], &["members"]),
    (
        &["triage_transition"],
        &["expected_revision", "expected_member_revisions"],
    ),
];

pub(super) fn required_arguments(method: &str) -> &'static [&'static str] {
    if method == "work_submit" && checklist_store_core::current_browser_claim_token().is_some() {
        return &["attempt_id", "evidence_manifest"];
    }
    REQUIRED_ARGUMENTS
        .iter()
        .find_map(|(methods, fields)| methods.contains(&method).then_some(*fields))
        .unwrap_or_default()
}
