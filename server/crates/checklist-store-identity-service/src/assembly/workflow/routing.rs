use super::*;

pub(super) fn group_kind_matches(args: &Value, kind: &str) -> bool {
    args.get("kind").is_none_or(|value| value == kind)
}

pub(super) fn triage_save_method(args: &Value) -> &'static str {
    if args.get("group_id").is_some() || args.get("triage_id").is_some() {
        "triage_edit"
    } else {
        "triage_create"
    }
}

pub(super) fn prepare_group_command(
    method: &'static str,
    args: &Value,
    mut command: &'static str,
    members: Vec<triages::transition::MemberId>,
    (epic, triage): (bool, bool),
) -> Result<Prepared, ReadError> {
    match (epic, triage) {
        (true, false) => {
            if method == "group_edit" && !group_kind_matches(args, "epic") {
                return Err(Error::InvalidInput.into());
            }
            let mapped = if method == "group_edit" { "epic_edit" } else { method };
            return Ok(Prepared::Epic(mapped));
        }
        (false, true) if method == "group_edit" => {
            if !group_kind_matches(args, "triage") {
                return Err(Error::InvalidInput.into());
            }
            command = "triage_edit";
        }
        (false, true) => (),
        (false, false) => return Err(Error::NotFound.into()),
        (true, true) => return Err(Error::Conflict.into()),
    }
    Ok(Prepared::Triage(command, members))
}

impl Preparation {
    pub async fn capability(&self, db: &mut PgConnection) -> Result<&'static str, Error> {
        Ok(match self.method {
            "triage_membership" => "group_membership",
            "triage_save" => triage_save_method(&self.args),
            "group_edit" => self.group_edit_method(db).await?,
            _ => self.method,
        })
    }

    async fn group_edit_method(&self, db: &mut PgConnection) -> Result<&'static str, Error> {
        let id = self.args["group_id"]
            .as_str()
            .or_else(|| self.args["epic_id"].as_str())
            .or_else(|| self.args["triage_id"].as_str())
            .ok_or(Error::InvalidInput)?;
        let epic: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.epics WHERE project_id=$1 AND id=$2)",
        )
        .bind(&self.project)
        .bind(id)
        .fetch_one(db)
        .await?;
        Ok(if epic { "epic_edit" } else { "triage_edit" })
    }

    pub async fn check_role(&self, db: &mut PgConnection, role: &str) -> Result<(), Error> {
        if shared_finding_role(self.method, role) || self.role(db).await? == role {
            Ok(())
        } else {
            Err(Error::Unauthorized)
        }
    }

    pub async fn role(&self, db: &mut PgConnection) -> Result<&'static str, Error> {
        if REVIEWER.contains(&self.method) || self.method == "batch_review_record" {
            return Ok("reviewer");
        }
        if self.method == "triage_orchestrate" {
            return Ok("orchestrator");
        }
        let phase: Option<String> = match self.method {
            "work_claim" | "batch_prepare" => self.args["phase"].as_str().map(str::to_owned),
            "batch_claim" | "batch_release" => {
                sqlx::query_scalar(
                    "SELECT phase FROM checklist.batches WHERE project_id=$1 AND id=$2",
                )
                .bind(&self.project)
                .bind(self.args["batch_id"].as_str())
                .fetch_optional(db)
                .await?
            }
            method if AUTHORITY.contains(&method) => self.authority_phase(db, method).await?,
            _ => None,
        };
        Ok(if phase.as_deref() == Some("review") {
            "reviewer"
        } else {
            "worker"
        })
    }

    async fn authority_phase(
        &self,
        db: &mut PgConnection,
        method: &str,
    ) -> Result<Option<String>, Error> {
        if let Some(attempt) = self.args["attempt_id"].as_str() {
            return Ok(sqlx::query_scalar(
                "SELECT phase FROM checklist.attempts WHERE project_id=$1 AND id=$2",
            )
            .bind(&self.project)
            .bind(attempt)
            .fetch_optional(db)
            .await?);
        }
        if method != "work_takeover" {
            return Ok(None);
        }
        let target = self.args["task_id"]
            .as_str()
            .or_else(|| self.args["key"].as_str());
        Ok(sqlx::query_scalar(
            "SELECT a.phase FROM checklist.tickets t JOIN checklist.attempts a
              ON a.project_id=t.project_id AND a.id=t.active_attempt_id
             WHERE t.project_id=$1 AND (t.id=$2 OR t.key=$2) ORDER BY (t.id=$2) DESC LIMIT 1",
        )
        .bind(&self.project)
        .bind(target)
        .fetch_optional(db)
        .await?)
    }
}

// Finding edits have their own author/current-reviewer and policy guards.
// A role match here never substitutes for the subsequent live grant check.
fn shared_finding_role(method: &str, role: &str) -> bool {
    matches!(method, "finding_severity_set" | "finding_waive")
        && matches!(role, "worker" | "reviewer")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finding_routes_accept_only_worker_and_reviewer_roles() {
        for method in ["finding_severity_set", "finding_waive"] {
            assert_finding_method_roles(method);
        }
    }

    fn assert_finding_method_roles(method: &str) {
        for role in ["worker", "reviewer"] {
            assert!(shared_finding_role(method, role));
        }
        for role in ["owner", "orchestrator", "assistant", ""] {
            assert!(!shared_finding_role(method, role));
        }
    }

    #[test]
    fn shared_findings_do_not_relax_phase_selected_workflow_routes() {
        for method in AUTHORITY.iter().chain(REVIEWER).chain(BATCH).chain(TRIAGE) {
            assert!(!shared_finding_role(method, "worker"));
            assert!(!shared_finding_role(method, "reviewer"));
        }
    }
}
