use super::*;
pub(super) struct ProjectClosure<'a> {
    pub proof: &'a NativeClosure<'a>,
    pub basis: &'a session::Basis<'a>,
    pub reference: &'a str,
    pub actor: &'a Actor,
    pub store: StoreGeneration,
}
#[derive(Default)]
pub(super) struct Outcome {
    pub released: Vec<String>,
    pub pending: Vec<String>,
    pub events: Vec<EventDraft>,
}
impl ProjectClosure<'_> {
    pub(super) async fn run(&self, db: &mut PgConnection, p: &str) -> Result<Outcome> {
        let matched = self.matched(db, p).await?;
        let mut outcome = Outcome::default();
        let mut remaining: BTreeSet<String> = matched.keys().cloned().collect();
        while !remaining.is_empty() {
            let leaves = leaves(&remaining, &matched)?;
            for id in leaves {
                remaining.remove(&id);
                self.release_leaf(db, p, &id, &matched[&id], &mut outcome)
                    .await?;
            }
        }
        if p == self.proof.project || !outcome.pending.is_empty() || !outcome.released.is_empty() {
            self.save_observation(db, p, &outcome).await?;
        }
        Ok(outcome)
    }
    async fn matched(
        &self,
        db: &mut PgConnection,
        p: &str,
    ) -> Result<BTreeMap<String, attempts::Attempt>> {
        let proof = self.proof;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id::text FROM checklist.attempts WHERE project_id=$1 AND session_id=$2
              AND authorization_generation=$3 AND state='active' AND details->>'installation'=$4
              AND details->>'execution_domain'=$5 ORDER BY id",
        )
        .bind(p)
        .bind(proof.session)
        .bind(proof.generation)
        .bind(proof.installation)
        .bind(proof.domain)
        .fetch_all(&mut *db)
        .await?;
        let mut matched = BTreeMap::new();
        for id in ids {
            matched.insert(id.clone(), attempts::load(db, p, &id).await?);
        }

        Ok(matched)
    }
    async fn release_leaf(
        &self,
        db: &mut PgConnection,
        p: &str,
        id: &str,
        attempt: &attempts::Attempt,
        outcome: &mut Outcome,
    ) -> Result<()> {
        if let Some(blocker) = self.blocker(db, p, id, attempt).await? {
            outcome
                .events
                .extend(self.pending(db, p, id, attempt, blocker).await?);
            outcome.pending.push(id.to_owned());
            return Ok(());
        }
        outcome
            .events
            .extend(self.release(db, p, id, attempt).await?);
        outcome.released.push(id.to_owned());
        Ok(())
    }
    async fn blocker(
        &self,
        db: &mut PgConnection,
        p: &str,
        id: &str,
        attempt: &attempts::Attempt,
    ) -> Result<Option<&'static str>> {
        if !attempt.same_store(self.store) {
            return Ok(Some("STALE_CLAIM"));
        }
        if !attempts::source_runs(db, p, id).await?.is_empty() {
            return Ok(Some("SOURCE_EXECUTION_ACTIVE"));
        }
        match attempts::require_no_writable_children(db, p, attempt).await {
            Err(Fault::Rule("CHILD_WRITERS_ACTIVE", _)) => Ok(Some("CHILD_WRITERS_ACTIVE")),
            result => {
                result?;
                Ok(None)
            }
        }
    }

    async fn pending(
        &self,
        db: &mut PgConnection,
        p: &str,
        id: &str,
        attempt: &attempts::Attempt,
        blocker: &str,
    ) -> Result<Vec<EventDraft>> {
        let (actor, reference) = (self.actor, self.reference);
        let mut events = Vec::new();
        let changed = sqlx::query(
                        "UPDATE checklist.attempts SET revision=revision+1,token_verifier=NULL,token_epoch=token_epoch+1,
                         details=details || jsonb_build_object('native_closure_pending',$3::text,'native_closure_blocker',$4::text)
                         WHERE project_id=$1 AND id=$2 AND details->>'native_closure_blocker' IS DISTINCT FROM $4",
                    ).bind(p).bind(id).bind(reference).bind(blocker).execute(&mut *db).await?;
        if changed.rows_affected() == 1 {
            events.push(actor.event(
                p,
                (&attempt.task, "task"),
                "native_closure_release_pending",
                attempt.revision + 1,
                json!({"attempt_id":id,"observation_ref":reference,"reason":blocker}),
            ));
        }

        Ok(events)
    }
    async fn release(
        &self,
        db: &mut PgConnection,
        p: &str,
        id: &str,
        attempt: &attempts::Attempt,
    ) -> Result<Vec<EventDraft>> {
        let (actor, reference, store) = (self.actor, self.reference, self.store);
        let mut work = Work {
            project: p,
            task: &attempt.task,
            actor: actor.clone(),
            binding: None,
            generation: store,
            ticket: tickets::raw(db, p, &attempt.task).await?,
            assigned_owner: false,
            settings: project(db, p).await?,
            events: Vec::new(),
        };
        claims::finish_for_pickup(db, &mut work, attempt, "released", "queued",
                    &json!({"native_closure_ref":reference,"native_closure_pending":null,"native_closure_blocker":null,
                           "reason":"Verified native closure."})).await?;
        let mut events = work.events;
        events.push(actor.event(
            p,
            (&attempt.task, "task"),
            "work_released_native_closure",
            work.ticket["revision"].as_i64().ok_or(Error::Conflict)?,
            json!({"attempt_id":id,"observation_ref":reference}),
        ));

        Ok(events)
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
fn leaves(
    remaining: &BTreeSet<String>,
    matched: &BTreeMap<String, attempts::Attempt>,
) -> Result<Vec<String>> {
    let parents: BTreeSet<&str> = remaining
        .iter()
        .filter_map(|id| matched[id].parent.as_deref())
        .collect();
    let leaves: Vec<String> = remaining
        .iter()
        .filter(|id| !parents.contains(id.as_str()))
        .cloned()
        .collect();
    if leaves.is_empty() {
        return Err(Error::Conflict.into());
    }

    Ok(leaves)
}
