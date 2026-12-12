use super::*;
pub(super) struct Dispatch<'a> {
    pub prepared: &'a Prepared,
    pub batch: &'a Value,
    pub subject: &'a Subject<'a>,
    pub allocated: &'a Value,
}
impl Dispatch<'_> {
    fn input(&self, member: &Value, proof: Option<&VerifiedFiles>) -> Result<Value> {
        let batch = self.batch;
        let frozen_files = member["file_scopes"].as_array().ok_or(Error::Conflict)?;
        if !frozen_files.is_empty() && proof.is_none() {
            return Err(Fault::code("FILE_ACCESS_REQUIRED"));
        }
        if proof.is_some_and(|proof| {
            serde_json::to_value(proof.files()).ok().as_ref() != Some(&member["file_scopes"])
        }) {
            return Err(Fault::Rule(
                "FILE_ACCESS_REQUIRED",
                json!({
                    "reason": "file_scope_proof_invalid",
                    "next_step": "Request a fresh proof matching the frozen batch file scopes."
                }),
            ));
        }
        let mut input = json!({"task_id":member["task_id"],"expected_revision":member["task_revision"],
            "phase":batch["phase"],"policy_revision":batch["policy_revision"],
            "file_scopes":member["file_scopes"],"lane_scopes":member["lane_scopes"]});
        for key in ["review_request_id", "target_manifest_id", "gate"] {
            if let Some(value) = member.get(key) {
                input[key] = value.clone();
            }
        }

        Ok(input)
    }
    pub(super) async fn claim(
        &self,
        db: &mut PgConnection,
        n: usize,
        member: &Value,
        proof: Option<&VerifiedFiles>,
    ) -> Result<TransactionWork<Value>> {
        let (prepared, batch, subject, allocated) =
            (self.prepared, self.batch, self.subject, self.allocated);
        let input = self.input(member, proof)?;
        if batch["phase"] == "review" {
            crate::review::targets::validate_claim_target_with_archives(
                db,
                &prepared.project,
                &input,
                subject,
                &prepared.archives,
            )
            .await
            .map_err(fault)?;
        }
        let authority = prepared.authority.get(n).ok_or(Error::Conflict)?;
        let claimed =
            if batch["phase"] == "implementation" && matches!(subject, Subject::Agent { .. }) {
                authority::apply_frozen_claim(
                    db,
                    authority,
                    &input,
                    borrowed(subject),
                    proof,
                    &authority::FrozenClaim {
                        batch: id(&batch["id"])?,
                        digest: string(&batch["digest"], 64, false)?,
                        attempt: id(&allocated[id(&member["task_id"])?])?,
                    },
                )
                .await
                .map_err(fault)?
            } else {
                authority::apply(
                    db,
                    authority,
                    "work_claim",
                    &input,
                    borrowed(subject),
                    proof,
                )
                .await
                .map_err(fault)?
            };

        Ok(claimed)
    }
    pub(super) async fn finish(
        &self,
        db: &mut PgConnection,
        member: &Value,
        claimed: TransactionWork<Value>,
        work: &mut TransactionWork<Value>,
    ) -> Result<(Value, String)> {
        let (prepared, batch, subject) = (self.prepared, self.batch, self.subject);
        let mut claim = merge(work, claimed);
        let attempt = id(&claim["id"])?.to_owned();
        if batch["phase"] == "review" {
            claim["review_requirement_snapshot"] =
                crate::review::pin_review_requirements(db, &prepared.project, &attempt, subject)
                    .await
                    .map_err(fault)?;
        }

        sqlx::query("UPDATE checklist.attempts SET details=details || $3::jsonb WHERE project_id=$1 AND id=$2")
            .bind(&prepared.project).bind(&attempt)
            .bind(json!({"batch_id":batch["id"],"batch_digest":batch["digest"]}))
            .execute(&mut *db).await?;
        claim["task_id"] = member["task_id"].clone();
        claim["batch_id"] = batch["id"].clone();
        claim["key"] = member["key"].clone();
        claim["title"] = member["title"].clone();

        Ok((claim, attempt))
    }
}
