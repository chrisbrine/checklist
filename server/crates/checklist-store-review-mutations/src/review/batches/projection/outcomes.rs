use super::*;
pub(super) async fn manifest(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
    batch: &Value,
    member: &Value,
    attempt: &Value,
) -> Result<Option<Value>> {
    let manifest: Option<Value> = if batch["phase"] == "review" {
        sqlx::query_scalar(
            "SELECT details || jsonb_build_object('id',id,'acceptance_revision',acceptance_revision)
             FROM checklist.manifests WHERE project_id=$1 AND task_id=$2 AND id=$3",
        ).bind(project).bind(task_id).bind(id(&member["target_manifest_id"])?)
         .fetch_optional(&mut *db).await?
    } else {
        sqlx::query_scalar(
            "SELECT details || jsonb_build_object('id',id,'acceptance_revision',acceptance_revision)
             FROM checklist.manifests WHERE project_id=$1 AND task_id=$2 AND attempt_id=$3
             ORDER BY created_at DESC,id DESC LIMIT 1",
        ).bind(project).bind(task_id).bind(id(&attempt["id"])?)
         .fetch_optional(&mut *db).await?
    };

    Ok(manifest)
}
pub(super) struct ReviewOutcome<'a> {
    pub project: &'a str,
    pub task_id: &'a str,
    pub task: &'a Value,
    pub manifest: &'a Value,
}
pub(super) enum GateResult {
    Gates(usize),
    Stopped(&'static str),
}
pub(super) enum Accepted {
    Verdicts(Vec<String>),
    Stopped(&'static str),
}
impl ReviewOutcome<'_> {
    pub(super) async fn gates(&self, db: &mut PgConnection) -> Result<GateResult> {
        let (project, task_id, manifest) = (self.project, self.task_id, self.manifest);
        let Some(gates) = manifest["required_gates"].as_array() else {
            return Ok(GateResult::Stopped("stale"));
        };
        let gates = gates
            .iter()
            .map(|gate| string(gate, 200, false))
            .collect::<Result<Vec<_>>>()?;
        let requests: Vec<Value> = sqlx::query_scalar(
        "SELECT details || jsonb_build_object('gate',gate,'state',state,'revision',revision,'id',id)
         FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3 ORDER BY created_at,id",
    ).bind(project).bind(task_id).bind(id(&manifest["id"])?)
     .fetch_all(&mut *db).await?;
        // Only the latest request of each gate decides the retained exact target.
        let mut latest = std::collections::BTreeMap::new();
        for request in requests {
            latest.insert(string(&request["gate"], 200, false)?.to_owned(), request);
        }
        if gates
            .iter()
            .filter_map(|gate| latest.get(*gate))
            .any(|request| matches!(request["state"].as_str(), Some("reject" | "rejected")))
        {
            return Ok(GateResult::Stopped("failed"));
        }
        if gates
            .iter()
            .filter_map(|gate| latest.get(*gate))
            .any(|request| request["state"] == "evidence_requested")
        {
            return Ok(GateResult::Stopped("evidence_requested"));
        }

        Ok(GateResult::Gates(gates.len()))
    }
    pub(super) async fn accepted(
        &self,
        db: &mut PgConnection,
        revision: &Value,
        gates: usize,
    ) -> Result<Accepted> {
        let (project, task_id, manifest) = (self.project, self.task_id, self.manifest);
        let accepted = match crate::review::verdicts::accepted_verdicts(
            db,
            project,
            task_id,
            id(&manifest["id"])?,
            integer(revision)?,
        )
        .await
        {
            Ok(accepted) => accepted,
            Err(Fault::Rule(_, _)) => {
                return Ok(Accepted::Stopped("stale"));
            }
            Err(error) => return Err(error),
        };
        if accepted.len() != gates {
            return Ok(Accepted::Stopped("remaining"));
        }
        let blocks: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.findings WHERE project_id=$1 AND task_id=$2
         AND state='open' AND severity<>'advice')",
        )
        .bind(project)
        .bind(task_id)
        .fetch_one(&mut *db)
        .await?;
        if blocks {
            return Ok(Accepted::Stopped("failed"));
        }

        Ok(Accepted::Verdicts(accepted))
    }
    pub(super) async fn finish(
        &self,
        db: &mut PgConnection,
        output: &mut Value,
        accepted: &[String],
        gates: usize,
    ) -> Result<()> {
        let (project, task_id, task) = (self.project, self.task_id, self.task);
        output["accepted"] = json!(true);
        output["accepted_verdict_ids"] = json!(accepted);
        output["acceptance_label"] = json!(if gates == 0 {
            "No review required"
        } else {
            "All required reviews accepted"
        });
        let waived: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.workflow_records WHERE project_id=$1 AND task_id=$2
         AND family='finding_resolution' AND state='waived')",
    )
    .bind(project)
    .bind(task_id)
    .fetch_one(&mut *db)
    .await?;
        if waived {
            output["acceptance_label"] = json!("Accepted with owner-waived findings");
        }
        output["state"] = json!(if output["completed"] == true {
            "completed"
        } else {
            "accepted"
        });
        if let Some(hold) = task.get("release_hold") {
            output["release_hold"] = hold.clone();
        }

        Ok(())
    }
}
