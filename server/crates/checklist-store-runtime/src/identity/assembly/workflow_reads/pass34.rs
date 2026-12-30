use super::{IdentityService, WorkflowRead};
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

impl IdentityService {
    pub(super) async fn submit_prepare_projection(&self, db: &mut PgConnection, i: &WorkflowRead<'_>) -> Result<Value, ReadError> {
        use checklist_store_review_mutations::review::submit_prepare;
        let loaded = submit_prepare::load(db, i.project, i.args, &review_actor(i), i.owner).await?;
        let items = loaded.native_capture_ids().into_iter().map(|c| (loaded.task_id.clone(), loaded.attempt_id.clone(), c));
        let verified = verified_captures(db, i.project, i.archives, items).await;
        let cursor = self.direction_cursor(db, i, &loaded.task_id).await?;
        Ok(submit_prepare::finish(&loaded, &verified, cursor)?)
    }

    pub(super) async fn work_validate_projection(&self, db: &mut PgConnection, i: &WorkflowRead<'_>) -> Result<Value, ReadError> {
        use checklist_store_authority::validate::{PreflightEnv, review_targets, run};
        use checklist_store_review_batches::source_selections;
        let selections = source_selections(db, i.project, i.method, i.args)
            .await
            .unwrap_or_default();
        let verified = verified_captures(db, i.project, i.archives, selections).await;
        let mut contexts = BTreeMap::new();
        for (rid, ctx_args) in review_targets(db, i.project, i.args).await? {
            contexts.insert(rid.clone(), fetch_review_context(db, i, &rid, &ctx_args).await?);
        }
        let env = PreflightEnv {
            proof: crate::review::direction_proof(&self.store), verified_captures: &verified,
            archive_backend: self.source_maintenance.is_some(), contexts: &contexts, owner: i.owner,
        };
        run(db, i.project, i.args, &review_actor(i), &env).await
    }

    pub(super) async fn prepare_assessment_projection(&self, db: &mut PgConnection, i: &WorkflowRead<'_>) -> Result<Value, ReadError> {
        use checklist_store_review_mutations::review::prepare_assessment;
        if i.owner { return Err(checklist_store_projects::Fault::code("HUMAN_CHANNEL_REQUIRED").into()); }
        let target = prepare_assessment::verify_claim_and_target(db, i.project, i.args, &review_actor(i)).await?;
        let ctx = crate::review::context_with_archives(db, i.project, &target.request_id, &target.context_args(), &i.agent(), i.archives).await?;
        let cursor = crate::review::mint_direction_cursor(&self.store, db, i.project, &target.task_id, &i.agent()).await?;
        Ok(prepare_assessment::build(db, &target, &ctx, cursor).await?)
    }
}

fn review_actor(i: &WorkflowRead<'_>) -> checklist_store_projects::Actor {
    let (issuer, generation) = if i.owner {
        Default::default()
    } else {
        (i.subject.issuer_id().into(), i.subject.generation())
    };
    checklist_store_projects::Actor {
        principal: i.subject.principal().into(),
        issuer,
        generation,
        key_version: 0,
        proof: None,
        command_id: String::new(),
    }
}

async fn verified_captures(
    db: &mut PgConnection,
    project: &str,
    archives: &crate::review::Archives,
    items: impl IntoIterator<Item = (String, String, String)>,
) -> BTreeSet<String> {
    use checklist_store_review_mutations::review::capture_verified;
    let mut out = BTreeSet::new();
    for (t, a, c) in items {
        if capture_verified(db, (project, &t, &a, &c), archives).await {
            out.insert(c);
        }
    }
    out
}

async fn fetch_review_context(db: &mut PgConnection, i: &WorkflowRead<'_>, rid: &str, ctx_args: &Value) -> Result<Result<Value, (&'static str, Value)>, ReadError> {
    let res = if i.owner {
        checklist_store_review_mutations::review::owner_context_with_archives(db, i.project, rid, ctx_args, i.subject.principal(), i.archives).await
    } else {
        crate::review::context_with_archives(db, i.project, rid, ctx_args, &i.agent(), i.archives).await
    };
    match res { Ok(v) => Ok(Ok(v)), Err(ReadError::Rule(c, d)) => Ok(Err((c, d))), Err(e) => Err(e) }
}
