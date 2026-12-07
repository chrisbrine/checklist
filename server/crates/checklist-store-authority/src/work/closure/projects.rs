use super::super::session_release::{Cause, Outcome, Release, SessionBinding};
use super::*;
pub(super) struct ProjectClosure<'a> {
    pub proof: &'a NativeClosure<'a>,
    pub basis: &'a session::Basis<'a>,
    pub reference: &'a str,
    pub actor: &'a Actor,
    pub store: StoreGeneration,
}
impl ProjectClosure<'_> {
    pub(super) async fn run(&self, db: &mut PgConnection, p: &str) -> Result<Outcome> {
        let target = SessionBinding {
            session: self.proof.session,
            generation: self.proof.generation,
            installation: self.proof.installation,
            domain: self.proof.domain,
        };
        let outcome = Release {
            target,
            reason: Cause::NativeClosure,
            reference: self.reference,
            actor: self.actor,
            store: self.store,
        }
        .run(db, p)
        .await?;
        if p == self.proof.project || !outcome.pending.is_empty() || !outcome.released.is_empty() {
            self.save_observation(db, p, &outcome).await?;
        }
        Ok(outcome)
    }
    async fn save_observation(
        &self,
        db: &mut PgConnection,
        p: &str,
        outcome: &Outcome,
    ) -> Result<()> {
        let (pending, released) = (&outcome.pending, &outcome.released);
        let proof = self.proof;
        let (reference, basis, registry, replacement, actor) = (
            self.reference,
            self.basis.label,
            self.basis.registry,
            self.basis.replacement,
            self.actor,
        );
        let state = if pending.is_empty() {
            "released"
        } else {
            "release_pending"
        };
        // A workflow row carries the durable observation and accumulates
        // released IDs on a retry. Use one canonical observation for resumption.
        let existing: Option<(String, Value)> = sqlx::query_as(
            "SELECT id::text,details::jsonb FROM checklist.workflow_records WHERE project_id=$1
                 AND parent_id=$2 AND family='native_closure' AND details->>'observation_ref'=$3",
        )
        .bind(p)
        .bind(proof.session)
        .bind(reference)
        .fetch_optional(&mut *db)
        .await?;
        let mut saved = existing
            .as_ref()
            .and_then(|(_, v)| v["released_attempt_ids"].as_array())
            .cloned()
            .unwrap_or_default();
        saved.extend(released.iter().map(|id| json!(id)));
        let mut observation = existing.as_ref().map(|(_, details)| details.clone()).unwrap_or_else(|| json!({"observation_ref":reference,"old_authorization_generation":proof.generation,
                "installation":proof.installation,"execution_domain":proof.domain,"provider":proof.provider,
                "evidence_basis":basis,"process_state":proof.process_state,"registry_state":registry,
                "replacement_execution_domain":replacement,"registry_digest":proof.registry_digest,
                "released_attempt_ids":[],"pending_attempt_ids":[]}));
        observation["released_attempt_ids"] = json!(saved);
        observation["pending_attempt_ids"] = json!(pending);
        let id = existing
            .as_ref()
            .map(|(id, _)| id.clone())
            .unwrap_or_else(|| {
                if p == proof.project {
                    reference.to_owned()
                } else {
                    new_id()
                }
            });
        sqlx::query(
                "INSERT INTO checklist.workflow_records(project_id,id,family,revision,parent_id,state,actor,created_at,details)
                 VALUES ($1,$2,'native_closure',1,$3,$4,$5,statement_timestamp(),$6)
                 ON CONFLICT(id) DO UPDATE SET revision=workflow_records.revision+1,state=excluded.state,
                   details=excluded.details WHERE workflow_records.state IS DISTINCT FROM excluded.state
                     OR workflow_records.details IS DISTINCT FROM excluded.details",
            ).bind(p).bind(id).bind(proof.session).bind(state).bind(&actor.principal).bind(observation).execute(&mut *db).await?;

        Ok(())
    }
}
