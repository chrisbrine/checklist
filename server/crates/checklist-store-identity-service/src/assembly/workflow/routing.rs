use super::*;

impl Preparation {
    pub async fn capability(&self, db: &mut PgConnection) -> Result<&'static str, Error> {
        Ok(match self.method {
            "triage_membership" => "group_membership",
            "triage_save" => triage_save_method(&self.args),
            "group_edit" => {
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
                if epic { "epic_edit" } else { "triage_edit" }
            }
            _ => self.method,
        })
    }

    pub async fn check_role(&self, db: &mut PgConnection, role: &str) -> Result<(), Error> {
        if self.role(db).await? == role {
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
            method if AUTHORITY.contains(&method) => {
                if let Some(attempt) = self.args["attempt_id"].as_str() {
                    sqlx::query_scalar(
                        "SELECT phase FROM checklist.attempts WHERE project_id=$1 AND id=$2",
                    )
                    .bind(&self.project)
                    .bind(attempt)
                    .fetch_optional(db)
                    .await?
                } else if method == "work_takeover" {
                    sqlx::query_scalar(
                        "SELECT a.phase FROM checklist.tickets t JOIN checklist.attempts a
                          ON a.project_id=t.project_id AND a.id=t.active_attempt_id
                         WHERE t.project_id=$1 AND (t.id=$2 OR t.key=$2) ORDER BY (t.id=$2) DESC LIMIT 1"
                    ).bind(&self.project).bind(self.args["task_id"].as_str().or_else(|| self.args["key"].as_str()))
                     .fetch_optional(db).await?
                } else {
                    None
                }
            }
            _ => None,
        };
        Ok(if phase.as_deref() == Some("review") {
            "reviewer"
        } else {
            "worker"
        })
    }
}
