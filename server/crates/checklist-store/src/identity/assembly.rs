//! Snapshot authority shared by the production registry and stream.

use super::{
    AgentAction, AuthError, IdentityService, Mutation, OwnerCommand, Subject,
    owner::check_agent_project,
};
use crate::{
    Error, Store,
    activity::{ActivityRequest, AuthorizeActivity, Coverage, CursorKey},
    admission::{
        Access, Authorize, Caller, Command, CommandDigest, CommandOutcome, Receipt, ReceiptBody,
        RemovalScope, Scope, Terminal, TransactionWork, designated_request_method,
    },
    base::Lane,
    projects::{self, Actor, Fault, ReadError, ResourceView, resource_etag},
};
use checklist_domain::identity::{Audience, Permission};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use std::sync::Arc;
use uuid::Uuid;

const WORKSPACE_ROLES: [&str; 3] = ["worker", "reviewer", "orchestrator"];

impl IdentityService {
    pub async fn session_list(
        &self,
        access: &str,
        project: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let task = args.get("task_id").map(projects::id).transpose()?;
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        if subject.audience() == Audience::Owner {
            grants(&mut tx, &subject, Some(project), None).await?;
        } else {
            let live = live_agent_actions(&mut tx, &subject, Some(project)).await?;
            if !live.is_some_and(|live| {
                WORKSPACE_ROLES.into_iter().any(|role| {
                    live.permits(AgentAction {
                        role,
                        ..read_action("session_list")
                    })
                })
            }) {
                return Err(Error::Unauthorized.into());
            }
        }
        if let Some(task) = task {
            crate::tickets::raw(&mut tx, project, task).await?;
        }
        let sessions: Vec<Value> = sqlx::query_scalar(
            "SELECT jsonb_strip_nulls(jsonb_build_object('id',s.id,'project_id',sp.project_id,
                'revision',s.revision,'label',s.details->>'label','provider',s.provider,
                'state',s.state,'last_seen',s.last_seen,
                'authorization_generation',s.authorization_generation::text))
             FROM checklist.session_projects sp JOIN checklist.sessions s ON s.id=sp.session_id
             WHERE sp.project_id=$1 AND ($2::text IS NULL OR EXISTS (
               SELECT FROM checklist.workflow_records w WHERE w.project_id=sp.project_id
                 AND w.task_id=$2 AND w.family='task_session' AND w.parent_id=s.id
                 AND w.state='linked' AND sp.status='active' AND s.state='active'
                 AND s.ended_at IS NULL AND sp.generation=s.authorization_generation
                 AND w.details->>'session_authorization_generation'=s.authorization_generation::text
             ) OR EXISTS (
               SELECT FROM checklist.attempts a WHERE a.project_id=sp.project_id AND a.task_id=$2
                 AND a.session_id=s.id AND a.authorization_generation=s.authorization_generation
             )) ORDER BY s.id LIMIT 2049",
        )
        .bind(project)
        .bind(task)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        if sessions.len() > 2048 {
            return Err(ReadError::Rule("RESULT_TOO_LARGE", json!({})));
        }
        Ok(json!({"sessions":sessions}))
    }

    pub async fn policy_preview(
        &self,
        access: &str,
        project: &str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        grants(
            &mut tx,
            &subject,
            Some(project),
            Some(read_action("policy_preview")),
        )
        .await?;
        let current = projects::project(&mut tx, project).await?;
        let result = preview_policy(&mut tx, project, &current, args).await?;
        tx.commit().await?;
        Ok(result)
    }

    pub fn compatibility_write<'a>(
        &'a self,
        access: &'a str,
        project: &'a str,
        method: &'static str,
        actions: &'a [AgentAction],
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, ReadError>> {
        Box::pin(async move {
            let make_input = |actor| CompatibilityWrite {
                project: project.to_owned(),
                method,
                args: args.clone(),
                actor,
                store: self.store.identity(),
                epoch: 0,
                role: "owner",
            };
            if audience(access)? == Audience::Owner {
                if method == "session_update" {
                    return Err(Error::Unauthorized.into());
                }
                return Ok(self
                    .submit_owner_with_work_fence(
                        access,
                        OwnerCommand {
                            method,
                            project: Some(project),
                            command_id: mutation.command_id,
                            admission: mutation.admission,
                            signature: mutation.signature,
                            args,
                            legacy_digest: None,
                            removal_scope: RemovalScope::Project,
                            removes_content: false,
                        },
                        true,
                        {
                            let input = make_input(Actor {
                                principal: String::new(),
                                issuer: String::new(),
                                generation: 0,
                                key_version: self.key_version,
                                proof: None,
                                command_id: mutation.command_id.to_owned(),
                            });
                            move |db, owner| {
                                let mut input = input.clone();
                                input.actor.principal = owner.principal().to_owned();
                                input.actor.proof = Some(owner.proof_id());
                                Box::pin(async move { input.apply(db).await })
                            }
                        },
                    )
                    .await?);
            }
            if mutation.signature.is_some() {
                return Err(Error::InvalidInput.into());
            }
            let (subject, action, grant_generation) = self
                .authorize_project_actions(access, project, actions)
                .await?;
            let mut input = make_input(Actor {
                principal: subject.principal.clone(),
                issuer: subject.id.clone(),
                generation: subject.generation,
                key_version: self.key_version,
                proof: None,
                command_id: mutation.command_id.to_owned(),
            });
            input.role = action.role;
            input.epoch = subject.epoch;
            let command = Command {
                caller: subject.caller(),
                scope: Scope::Project {
                    id: project,
                    grant_generation,
                },
                method,
                wire_id: mutation.command_id,
                proof: mutation.admission,
                digest: CommandDigest::from_normalized(method, Some(project), args)?,
                legacy_digest: None,
                removal_scope: RemovalScope::Project,
                removes_content: false,
            };
            let authority = CompatibilityAuthority {
                identity: self,
                access,
                project,
                action,
            };
            Ok(self
                .store
                .submit(&command, &authority, async move |db| {
                    let input = input.clone();
                    let run: super::CommandFuture<'_> =
                        Box::pin(async move { input.apply(db).await });
                    run.await
                })
                .await?)
        })
    }
}

struct CompatibilityAuthority<'a> {
    identity: &'a IdentityService,
    access: &'a str,
    project: &'a str,
    action: AgentAction,
}

impl Authorize for CompatibilityAuthority<'_> {
    fn prepares_new(&self) -> bool {
        true
    }

    async fn prepare_new(&self, db: &mut PgConnection) -> Result<(), Error> {
        projects::lock_project_work(db, self.project).await
    }

    async fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        let Caller::Issuer {
            id,
            principal,
            generation,
            authority_epoch,
            ..
        } = caller
        else {
            return Err(Error::Unauthorized);
        };
        if scope.project() != Some(self.project)
            || !matches!(access, Access::Command { method } if method == self.action.method)
        {
            return Err(Error::Unauthorized);
        }
        let subject = self
            .identity
            .check_access(db, self.access, Audience::Agent, authority_epoch)
            .await?;
        if subject.id != id || subject.principal != principal || subject.generation != generation {
            return Err(Error::Unauthorized);
        }
        check_agent_project(db, &subject, scope, self.action).await
    }
}

#[derive(Clone)]
struct CompatibilityWrite {
    project: String,
    method: &'static str,
    args: Value,
    actor: Actor,
    store: crate::base::Identity,
    epoch: i64,
    role: &'static str,
}

impl CompatibilityWrite {
    async fn apply(&self, db: &mut PgConnection) -> Result<TransactionWork<CommandOutcome>, Error> {
        let mut events = Vec::new();
        let outcome = match self.change(db, &mut events).await {
            Ok(data) => Terminal::Success(ReceiptBody::Inline(data)),
            Err(Fault::Rule(code, details)) => Terminal::Failure {
                code: code.to_owned(),
                body: Some(ReceiptBody::Inline(details)),
            },
            Err(Fault::Store(error)) => return Err(error),
        };
        let mut work = TransactionWork::new(CommandOutcome::Complete(outcome));
        work.events = events;
        Ok(work)
    }

    async fn change(
        &self,
        db: &mut PgConnection,
        events: &mut Vec<crate::events::EventDraft>,
    ) -> Result<Value, Fault> {
        let project = &self.project;
        let fields: &[&str] = match self.method {
            "session_update" => &["state", "observation", "expected_revision"],
            "policy_propose" => &["policy", "mode"],
            "policy_apply" => &[
                "policy",
                "mode",
                "proposal_id",
                "digest",
                "reason",
                "expected_revision",
            ],
            "policy_acknowledge" => &[
                "attempt_id",
                "claim_token",
                "task_id",
                "reason",
                "expected_revision",
            ],
            "project_icon_clear" => &["expected_revision"],
            _ => return Err(Fault::code("NOT_FOUND")),
        };
        if self
            .args
            .as_object()
            .is_none_or(|args| !args.keys().all(|key| fields.contains(&key.as_str())))
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let current = projects::project(db, project).await?;
        if current["archived"] == true {
            return Err(Fault::code("PROJECT_ARCHIVED"));
        }
        match self.method {
            "session_update" => self.update_session(db, events).await,
            "policy_propose" => self.propose_policy(db, &current, events).await,
            "policy_apply" => self.apply_policy(db, &current, events).await,
            "policy_acknowledge" => self.acknowledge_policy(db, events).await,
            "project_icon_clear" => self.clear_icon(db, &current, events).await,
            _ => Err(Fault::code("NOT_FOUND")),
        }
    }

    async fn update_session(
        &self,
        db: &mut PgConnection,
        events: &mut Vec<crate::events::EventDraft>,
    ) -> Result<Value, Fault> {
        let args = &self.args;
        let session = &self.actor.issuer;
        if args.get("state").is_some()
            && !matches!(args["state"].as_str(), Some("active" | "connected"))
        {
            return Err(Fault::code("FORBIDDEN"));
        }
        let observation = args
            .get("observation")
            .map(|value| {
                let bytes = serde_json::to_vec(value).map_err(|_| Error::InvalidInput)?;
                if !matches!(value, Value::Object(_) | Value::String(_)) || bytes.len() > 8192 {
                    return Err(Error::InvalidInput);
                }
                Ok(value)
            })
            .transpose()?;
        let revision = args["expected_revision"]
            .as_i64()
            .filter(|r| *r > 0)
            .ok_or(Error::InvalidInput)?;
        let data: Option<Value> = sqlx::query_scalar(
            "UPDATE checklist.sessions s SET revision=s.revision+1,last_seen=statement_timestamp(),
                 details=s.details || jsonb_strip_nulls(jsonb_build_object('observation',$5::jsonb))
             FROM checklist.session_projects sp
             WHERE s.id=$1 AND s.revision=$2 AND s.authorization_generation=$3
               AND s.state='active' AND s.ended_at IS NULL AND sp.project_id=$4
               AND sp.session_id=s.id AND sp.generation=$3 AND sp.status='active'
             RETURNING jsonb_strip_nulls(jsonb_build_object('id',s.id,'project_id',sp.project_id,
               'revision',s.revision,'label',s.details->>'label','provider',s.provider,
               'state',s.state,'last_seen',s.last_seen,'authorization_generation',s.authorization_generation::text))",
        ).bind(session).bind(revision).bind(self.actor.generation).bind(&self.project)
            .bind(observation).fetch_optional(db).await?;
        let data = data.ok_or_else(|| Fault::code("REVISION_CONFLICT"))?;
        events.push(self.actor.event(
            &self.project,
            session,
            "session",
            "session_updated",
            revision + 1,
            json!({}),
        ));
        Ok(data)
    }

    async fn propose_policy(
        &self,
        db: &mut PgConnection,
        current: &Value,
        events: &mut Vec<crate::events::EventDraft>,
    ) -> Result<Value, Fault> {
        let mut preview = preview_policy(db, &self.project, current, &self.args).await?;
        let id = projects::new_id();
        preview["id"] = json!(id);
        preview["revision"] = json!(1);
        preview["state"] = json!("proposed");
        preview["proposed_by"] = json!(self.actor.principal);
        let saved = sqlx::query_scalar(
            "INSERT INTO checklist.workflow_records
                 (id,project_id,family,revision,state,actor,created_at,details)
             VALUES ($1,$2,'policy_proposal',1,'proposed',$3,statement_timestamp(),$4)
             RETURNING details || jsonb_build_object('created_at',created_at)",
        )
        .bind(&id)
        .bind(&self.project)
        .bind(&self.actor.principal)
        .bind(preview)
        .fetch_one(db)
        .await?;
        events.push(self.actor.event(
            &self.project,
            &id,
            "policy_proposal",
            "policy_proposed",
            1,
            json!({"project_revision":current["revision"]}),
        ));
        Ok(saved)
    }

    async fn apply_policy(
        &self,
        db: &mut PgConnection,
        current: &Value,
        events: &mut Vec<crate::events::EventDraft>,
    ) -> Result<Value, Fault> {
        let revision = current["revision"].as_i64().ok_or(Error::Conflict)?;
        projects::revision(&self.args, revision)?;
        if self.actor.proof.is_none() && current["policy"]["agent_rule_changes"] != "allowed" {
            return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
        }
        let reason = if self.actor.proof.is_none() || self.args.get("reason").is_some() {
            Some(projects::string(&self.args["reason"], 2000, false)?)
        } else {
            None
        };
        let project = &self.project;
        let proposal = self.args.get("proposal_id").map(projects::id).transpose()?;
        let proposal_args;
        let args = if let Some(proposal) = proposal {
            if self.args.get("policy").is_some() || self.args.get("mode").is_some() {
                return Err(Fault::code("INVALID_INPUT"));
            }
            proposal_args = sqlx::query_scalar::<_, Value>(
                "SELECT details FROM checklist.workflow_records WHERE id=$1 AND project_id=$2
                    AND family='policy_proposal' AND state='proposed' FOR UPDATE",
            )
            .bind(proposal)
            .bind(project)
            .fetch_optional(&mut *db)
            .await?
            .ok_or_else(|| Fault::code("POLICY_CHANGED"))?;
            if proposal_args["digest"].as_str().is_none()
                || self.args["digest"] != proposal_args["digest"]
            {
                return Err(Fault::code("POLICY_CHANGED"));
            }
            &proposal_args
        } else {
            &self.args
        };
        let preview = preview_policy(db, project, current, args).await?;
        if proposal.is_some() && preview["digest"] != args["digest"] {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
        let checkpoint_active = preview["mode"] == "checkpoint_active";
        let active = preview["active_rounds"].as_array().ok_or(Error::Conflict)?;
        if checkpoint_active
            && preview["submitted_rounds"]
                .as_array()
                .is_some_and(|rounds| !rounds.is_empty())
        {
            // The manifest is an immutable review target. Reconciliation must
            // update its completion rules through the review transaction.
            return Err(Fault::Rule(
                "POLICY_DENIED",
                json!({
                    "reason":"submitted_round_requires_reconciliation"
                }),
            ));
        }
        if checkpoint_active
            && self.actor.proof.is_none()
            && active
                .iter()
                .any(|round| round["session_id"] == self.actor.issuer)
        {
            return Err(Fault::code("POLICY_DENIED"));
        }
        let old_version = current["policy_revision"].as_i64().ok_or(Error::Conflict)?;
        let version = old_version + 1;
        let policy = &preview["policy"];
        for (revision, policy) in [(old_version, &current["policy"]), (version, policy)] {
            let saved = sqlx::query(
                "INSERT INTO checklist.project_revisions
                   (project_id,id,family,revision,version,created_at,details)
                 VALUES($1,$2,'policy_revision',1,$3,statement_timestamp(),$4)
                 ON CONFLICT(project_id,family,version) DO NOTHING",
            )
            .bind(project)
            .bind(projects::new_id())
            .bind(revision)
            .bind(json!({"policy":policy}))
            .execute(&mut *db)
            .await?;
            if revision == version && saved.rows_affected() != 1 {
                return Err(Error::Conflict.into());
            }
        }
        sqlx::query(
            "UPDATE checklist.projects SET revision=revision+1,policy_revision=$2,
               updated_at=statement_timestamp(),details=details || $3::jsonb WHERE id=$1",
        )
        .bind(project)
        .bind(version)
        .bind(json!({"policy":policy,"policy_apply_mode":preview["mode"]}))
        .execute(&mut *db)
        .await?;
        if let Some(proposal) = proposal {
            sqlx::query(
                "UPDATE checklist.workflow_records SET revision=revision+1,state='applied',
                   details=details||'{\"state\":\"applied\",\"revision\":2}'::jsonb WHERE id=$1",
            )
            .bind(proposal)
            .execute(&mut *db)
            .await?;
        }
        for round in active {
            let revoked = round["authority_revoked"] == true;
            if checkpoint_active || revoked {
                let mut patch = json!({});
                if revoked {
                    patch["policy_authority_revoked"] = json!(true);
                }
                if checkpoint_active {
                    patch["pending_policy_snapshot"] = projects::effective_policy(
                        policy,
                        round["task_kind"].as_str().unwrap_or("work"),
                    );
                    patch["pending_policy_revision"] = json!(version);
                    patch["pending_policy_checkpoint_revision"] =
                        json!(round["revision"].as_i64().ok_or(Error::Conflict)? + 1);
                }
                sqlx::query(
                    "UPDATE checklist.attempts SET revision=revision+1,details=details || $3::jsonb ||
                       CASE WHEN $4 THEN jsonb_build_object('pending_policy_checkpoint',details->'last_checkpoint')
                            ELSE '{}'::jsonb END
                     WHERE project_id=$1 AND id=$2 AND state='active'",
                ).bind(project).bind(projects::id(&round["attempt_id"])?)
                 .bind(patch).bind(checkpoint_active).execute(&mut *db).await?;
            }
        }
        if checkpoint_active {
            for task in preview["affected_tasks"]
                .as_array()
                .ok_or(Error::Conflict)?
            {
                if task["active"] == true || task["current_manifest_id"].is_string() {
                    sqlx::query(
                        "UPDATE checklist.tickets SET revision=revision+1,updated_at=statement_timestamp(),
                           details=details || $3::jsonb WHERE project_id=$1 AND id=$2",
                    ).bind(project).bind(projects::id(&task["task_id"])?)
                     .bind(json!({"pending_policy_revision":version,
                       "pending_policy_snapshot":projects::effective_policy(policy, task["kind"].as_str().unwrap_or("work"))}))
                     .execute(&mut *db).await?;
                }
            }
        }
        events.push(self.actor.event(
            project,
            project,
            "project",
            "policy_updated",
            revision + 1,
            json!({"mode":preview["mode"],"policy_revision":version,"reason":reason,
                "origin":self.actor.origin(),"external_processes_stopped":false}),
        ));
        Ok(projects::project(db, project).await?)
    }

    async fn clear_icon(
        &self,
        db: &mut PgConnection,
        current: &Value,
        events: &mut Vec<crate::events::EventDraft>,
    ) -> Result<Value, Fault> {
        if self.actor.proof.is_none() && current["policy"]["agent_rule_changes"] != "allowed" {
            return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
        }
        let revision = current["revision"].as_i64().ok_or(Error::Conflict)?;
        projects::revision(&self.args, revision)?;
        sqlx::query(
            "UPDATE checklist.projects SET revision=revision+1,updated_at=statement_timestamp(),
               details=details-'icon_path'-'icon_asset' WHERE id=$1",
        )
        .bind(&self.project)
        .execute(&mut *db)
        .await?;
        events.push(self.actor.event(
            &self.project,
            &self.project,
            "project",
            "project_icon_cleared",
            revision + 1,
            json!({}),
        ));
        Ok(projects::project(db, &self.project).await?)
    }

    async fn acknowledge_policy(
        &self,
        db: &mut PgConnection,
        events: &mut Vec<crate::events::EventDraft>,
    ) -> Result<Value, Fault> {
        let args = &self.args;
        let project = &self.project;
        let reason = projects::string(&args["reason"], 2000, false)?;
        let attempt;
        let task = if self.actor.proof.is_none() {
            let attempt_id = projects::id(&args["attempt_id"])?;
            let token = args["claim_token"]
                .as_str()
                .filter(|s| s.len() == 64)
                .ok_or_else(|| Fault::code("STALE_CLAIM"))?;
            let row: Option<(String, String, i64, Value, Vec<u8>)> = sqlx::query_as(
                "SELECT a.task_id::text,a.phase,a.revision::bigint,a.details,a.token_verifier::bytea
                 FROM checklist.attempts a JOIN checklist.identity_broker_sessions b ON b.session_id=a.session_id
                 WHERE a.project_id=$1 AND a.id=$2 AND a.session_id=$3 AND a.principal=$4
                   AND a.authorization_generation=$5 AND a.state='active' AND a.token_verifier IS NOT NULL
                   AND a.authority_incarnation=$6 AND a.authority_epoch=$7
                   AND a.details->>'workspace_id'=b.workspace_id
                   AND a.details->>'workspace_revision'=b.workspace_revision::text
                   AND a.details->>'installation'=b.attestation->>'native_installation'
                   AND a.details->>'execution_domain'=b.attestation->>'binding_scope'
                 FOR UPDATE OF a",
            ).bind(project).bind(attempt_id).bind(&self.actor.issuer).bind(&self.actor.principal)
             .bind(self.actor.generation).bind(self.store.incarnation).bind(self.epoch)
             .fetch_optional(&mut *db).await?;
            let (task, phase, revision, details, verifier) =
                row.ok_or_else(|| Fault::code("STALE_CLAIM"))?;
            let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, token.as_bytes());
            if ring::hmac::verify(&key, b"checklist.work.claim.v1", &verifier).is_err() {
                return Err(Fault::code("STALE_CLAIM"));
            }
            if phase != "review" && self.role == "reviewer"
                || details["policy_authority_revoked"] == true
            {
                return Err(Fault::code("POLICY_DENIED"));
            }
            if args.get("task_id").is_some_and(|id| id != &task) {
                return Err(Fault::code("STALE_CLAIM"));
            }
            let version = details["pending_policy_revision"]
                .as_i64()
                .ok_or_else(|| Fault::code("INVALID_TRANSITION"))?;
            if details["pending_policy_checkpoint_revision"]
                .as_i64()
                .is_none_or(|before| revision <= before)
                || details["last_checkpoint"].is_null()
                || details["last_checkpoint"] == details["pending_policy_checkpoint"]
            {
                return Err(Fault::code("CHECKPOINT_REQUIRED"));
            }
            let checkpoint: Option<String> = sqlx::query_scalar(
                "SELECT id::text FROM checklist.workflow_records
                 WHERE project_id=$1 AND task_id=$2 AND parent_id=$3
                   AND family='checkpoint' AND actor=$4
                 ORDER BY created_at DESC,id DESC LIMIT 1",
            )
            .bind(project)
            .bind(&task)
            .bind(attempt_id)
            .bind(&self.actor.principal)
            .fetch_optional(&mut *db)
            .await?;
            if checkpoint
                .as_deref()
                .is_none_or(|id| details["pending_policy_checkpoint_id"] == id)
            {
                return Err(Fault::code("CHECKPOINT_REQUIRED"));
            }
            sqlx::query(
                "UPDATE checklist.attempts SET revision=revision+1,policy_revision=$3,details=
                   (details-'pending_policy_snapshot'-'pending_policy_revision'
                    -'pending_policy_checkpoint_revision'-'pending_policy_checkpoint_id'-'pending_policy_checkpoint') ||
                   jsonb_build_object('policy_snapshot',$4::jsonb,'policy_acknowledged_at',statement_timestamp())
                 WHERE project_id=$1 AND id=$2",
            ).bind(project).bind(attempt_id).bind(version).bind(&details["pending_policy_snapshot"])
             .execute(&mut *db).await?;
            attempt = Some((
                attempt_id,
                version,
                details["pending_policy_snapshot"].clone(),
            ));
            task
        } else {
            if args.get("attempt_id").is_some() || args.get("claim_token").is_some() {
                return Err(Fault::code("FORBIDDEN"));
            }
            attempt = None;
            projects::id(&args["task_id"])?.to_owned()
        };
        let current = crate::tickets::raw(db, project, &task).await?;
        let revision = current["revision"].as_i64().ok_or(Error::Conflict)?;
        if self.actor.proof.is_some() {
            projects::revision(args, revision)?;
            if !current["active_attempt_id"].is_null() {
                return Err(Fault::code("CLAIM_CONFLICT"));
            }
        }
        let version = current["pending_policy_revision"]
            .as_i64()
            .or(attempt.as_ref().map(|(_, version, _)| *version))
            .ok_or_else(|| Fault::code("INVALID_TRANSITION"))?;
        let policy = current
            .get("pending_policy_snapshot")
            .or(attempt.as_ref().map(|(_, _, policy)| policy))
            .filter(|policy| policy.is_object())
            .ok_or(Error::Conflict)?;
        let manifest = current["current_manifest_id"].as_str();
        if let Some(manifest) = manifest {
            let snapshot = sqlx::query_scalar::<_, Option<Value>>(
                "SELECT details->'policy_snapshot' FROM checklist.manifests
                   WHERE project_id=$1 AND task_id=$2 AND id=$3",
            )
            .bind(project)
            .bind(&task)
            .bind(manifest)
            .fetch_one(&mut *db)
            .await?;
            if snapshot.as_ref() != Some(policy) {
                return Err(Fault::Rule(
                    "POLICY_DENIED",
                    json!({
                        "reason":"submitted_round_requires_reconciliation"
                    }),
                ));
            }
        }
        sqlx::query(
            "UPDATE checklist.tickets SET revision=revision+1,updated_at=statement_timestamp(),
               details=(details-'pending_policy_revision'-'pending_policy_snapshot')||$3::jsonb
             WHERE project_id=$1 AND id=$2",
        )
        .bind(project)
        .bind(&task)
        .bind(
            json!({"completion_policy_revision":version,"completion_policy_snapshot":policy,
            "completion_policy_manifest_id":manifest}),
        )
        .execute(&mut *db)
        .await?;
        events.push(self.actor.event(
            project,
            &task,
            "ticket",
            "policy_acknowledged",
            revision + 1,
            json!({"policy_revision":version,"reason":reason}),
        ));
        let mut result = json!({"task":crate::tickets::get(db, project, &task).await?});
        if let Some((attempt, _, _)) = attempt {
            result["attempt"] = sqlx::query_scalar(
                "SELECT jsonb_build_object('id',id,'task_id',task_id,'project_id',project_id,
                    'revision',revision,'state',state,'phase',phase,'policy_revision',policy_revision)
                 FROM checklist.attempts WHERE project_id=$1 AND id=$2",
            ).bind(project).bind(attempt).fetch_one(db).await?;
        }
        Ok(result)
    }
}

fn normalize_policy(raw: &Value, current: &Value) -> Result<Value, Fault> {
    let allowed_fields = [
        "routing_preset",
        "allowed_providers",
        "roles",
        "required_gates",
        "task_kind_overrides",
        "review_batch_policy",
        "lane_capacities",
        "assistant_relay_grants",
        "coordinator_session_id",
        "allow_human_decision_evidence",
        "review_requirements",
        "agent_rule_changes",
        "release_set_holds",
    ];
    let fields = raw.as_object().ok_or(Error::InvalidInput)?;
    if !fields
        .keys()
        .all(|field| allowed_fields.contains(&field.as_str()))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if let Some(proposed_switch) = raw.get("agent_rule_changes")
        && proposed_switch != &current["policy"]["agent_rule_changes"]
    {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
    }
    if let Some(assistant) = raw.get("assistant_relay_grants")
        && assistant
            .as_object()
            .is_none_or(|grants| grants.values().any(|value| value != false))
    {
        return Err(Fault::code("FORBIDDEN"));
    }
    for (field, values) in [
        (
            "routing_preset",
            &["shared", "claude_coordinates", "codex_led"][..],
        ),
        (
            "review_batch_policy",
            &["complete_passing_independently", "hold_passing_for_batch"],
        ),
    ] {
        if raw.get(field).is_some() && !raw[field].as_str().is_some_and(|v| values.contains(&v)) {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    for field in ["allow_human_decision_evidence", "release_set_holds"] {
        if raw.get(field).is_some() && !raw[field].is_boolean() {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    if raw.get("allowed_providers").is_some_and(|v| !v.is_array())
        || raw.get("roles").is_some_and(|v| !v.is_object())
        || raw
            .get("review_requirements")
            .is_some_and(|v| !v.is_object())
        || raw
            .get("task_kind_overrides")
            .is_some_and(|v| !v.is_array())
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if let Some(lanes) = raw.get("lane_capacities")
        && lanes.as_object().is_none_or(|lanes| {
            lanes.len() > 16
                || lanes.iter().any(|(name, units)| {
                    name.len() > 80
                        || !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                        || !name.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                        })
                        || !units
                            .as_i64()
                            .is_some_and(|units| (1..=32).contains(&units))
                })
        })
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let mut policy = projects::effective_policy(raw, "");
    policy["agent_rule_changes"] = current["policy"]["agent_rule_changes"].clone();
    if let Some(coordinator) = raw.get("coordinator_session_id") {
        projects::id(coordinator)?;
    }
    let providers = policy["allowed_providers"]
        .as_array()
        .ok_or(Error::InvalidInput)?;
    if providers.is_empty() || !valid_choices(providers, &["codex", "claude"]) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    validate_policy_rules(&policy, providers)?;
    if let Some(requirements) = policy.get("review_requirements") {
        validate_review_requirements(requirements)?;
    }
    let kinds = policy["task_kind_overrides"]
        .as_array()
        .ok_or(Error::InvalidInput)?;
    let mut seen = std::collections::BTreeSet::new();
    for rules in kinds {
        let kind = rules["kind"].as_str().ok_or(Error::InvalidInput)?;
        if !["work", "bug", "asset", "playtest", "question"].contains(&kind)
            || !seen.insert(kind)
            || rules.as_object().is_none_or(|fields| {
                fields.len() < 2
                    || !fields.keys().all(|field| {
                        matches!(
                            field.as_str(),
                            "kind" | "required_gates" | "roles" | "allow_human_decision_evidence"
                        )
                    })
            })
            || rules
                .get("allow_human_decision_evidence")
                .is_some_and(|v| !v.is_boolean())
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        validate_policy_rules(rules, providers)?;
    }
    if serde_json::to_vec(&policy)
        .map_err(|_| Error::InvalidInput)?
        .len()
        > 64 * 1024
    {
        return Err(Fault::code("RESULT_TOO_LARGE"));
    }
    Ok(policy)
}

fn valid_choices(values: &[Value], allowed: &[&str]) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    values.iter().all(|value| {
        value
            .as_str()
            .is_some_and(|v| allowed.contains(&v) && seen.insert(v))
    })
}

fn validate_review_requirements(config: &Value) -> Result<(), Fault> {
    const KINDS: &[&str] = &["work", "bug", "asset", "playtest", "question"];
    const EVIDENCE: &[&str] = &["reviewer_report", "source_capture", "image", "text_record"];
    if config.as_object().is_none_or(|fields| {
        !fields
            .keys()
            .all(|key| matches!(key.as_str(), "default" | "kind_overrides"))
    }) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let overrides = config
        .get("kind_overrides")
        .map(|value| {
            value
                .as_array()
                .filter(|rows| rows.len() <= KINDS.len())
                .ok_or(Error::InvalidInput)
        })
        .transpose()?;
    let mut kinds = std::collections::BTreeSet::new();
    for row in overrides.into_iter().flatten() {
        if row.as_object().is_none_or(|row| row.len() != 2)
            || !row["kind"]
                .as_str()
                .is_some_and(|kind| KINDS.contains(&kind) && kinds.insert(kind))
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    for rule in config.get("default").into_iter().chain(
        overrides
            .into_iter()
            .flatten()
            .map(|row| &row["requirement"]),
    ) {
        if rule.as_object().is_none_or(|fields| fields.len() != 3) {
            return Err(Fault::code("INVALID_INPUT"));
        }
        projects::string(&rule["reject_bar"], 4000, false)?;
        if !rule["required_evidence_types"]
            .as_array()
            .is_some_and(|classes| valid_choices(classes, EVIDENCE))
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let checks = rule["checks"]
            .as_array()
            .filter(|checks| checks.len() <= 20)
            .ok_or(Error::InvalidInput)?;
        let mut ids = std::collections::BTreeSet::new();
        for check in checks {
            if check.as_object().is_none_or(|fields| fields.len() != 2)
                || !ids.insert(projects::string(&check["id"], 256, false)?)
            {
                return Err(Fault::code("INVALID_INPUT"));
            }
            projects::string(&check["text"], 2000, false)?;
        }
    }
    Ok(())
}

fn validate_policy_rules(policy: &Value, providers: &[Value]) -> Result<(), Fault> {
    if let Some(gates) = policy.get("required_gates")
        && !gates
            .as_array()
            .is_some_and(|gates| valid_choices(gates, &["review", "human_approval"]))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if let Some(roles) = policy.get("roles") {
        for (role, rule) in roles.as_object().ok_or(Error::InvalidInput)? {
            if !["coordinator", "implementer", "reviewer"].contains(&role.as_str())
                || rule.as_object().is_none_or(|rule| {
                    !rule.keys().all(|key| {
                        matches!(
                            key.as_str(),
                            "providers" | "preferred_provider" | "preferred_models"
                        )
                    })
                })
            {
                return Err(Fault::code("INVALID_INPUT"));
            }
            let selected = rule["providers"].as_array().ok_or(Error::InvalidInput)?;
            let mut seen = std::collections::BTreeSet::new();
            if selected.is_empty()
                || !selected.iter().all(|p| {
                    p.as_str()
                        .is_some_and(|name| providers.contains(p) && seen.insert(name))
                })
            {
                return Err(Fault::code("POLICY_DENIED"));
            }
            if !rule["preferred_provider"].is_null()
                && !selected.contains(&rule["preferred_provider"])
            {
                return Err(Fault::code("INVALID_INPUT"));
            }
            if let Some(models) = rule.get("preferred_models") {
                let mut seen = std::collections::BTreeSet::new();
                if models.as_array().is_none_or(|models| {
                    models.len() > 8
                        || !models.iter().all(|m| {
                            m.as_str()
                                .is_some_and(|m| !m.is_empty() && m.len() <= 160 && seen.insert(m))
                        })
                }) {
                    return Err(Fault::code("INVALID_INPUT"));
                }
            }
        }
    }
    Ok(())
}

async fn preview_policy(
    db: &mut PgConnection,
    project: &str,
    current: &Value,
    args: &Value,
) -> Result<Value, Fault> {
    use checklist_domain::identity::Digest;
    let mode = match args.get("mode") {
        None => "future_attempts",
        Some(value) => value
            .as_str()
            .filter(|mode| matches!(*mode, "future_attempts" | "checkpoint_active"))
            .ok_or(Error::InvalidInput)?,
    };
    let policy = normalize_policy(&args["policy"], current)?;
    let tasks: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('task_id',t.id,'revision',t.revision,'key',t.key,'title',t.title,
                  'kind',coalesce(t.kind,'work'),'status_category',s.category,'active',t.active_attempt_id IS NOT NULL,
                  'current_manifest_id',t.current_manifest_id)
         FROM checklist.tickets t JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND NOT(t.purged OR t.trashed OR t.archived)
           AND s.category NOT IN ('done','canceled','cancelled')
         ORDER BY t.storage_order LIMIT 1001",
    ).bind(project).fetch_all(&mut *db).await?;
    let mut active: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('attempt_id',a.id,'revision',a.revision,'task_id',a.task_id,'key',t.key,
                  'title',t.title,'task_kind',coalesce(t.kind,'work'),'session_id',a.session_id,
                  'provider',s.provider,'role',CASE WHEN a.phase='review' THEN 'reviewer' ELSE 'implementer' END)
         FROM checklist.attempts a JOIN checklist.tickets t ON t.project_id=a.project_id AND t.id=a.task_id
           LEFT JOIN checklist.sessions s ON s.id=a.session_id
         WHERE a.project_id=$1 AND a.state='active' ORDER BY a.started_at,a.id LIMIT 1001",
    ).bind(project).fetch_all(&mut *db).await?;
    if tasks.len() > 1000 || active.len() > 1000 {
        return Err(Fault::code("RESULT_TOO_LARGE"));
    }
    let mut affected = Vec::new();
    let mut queued = Vec::new();
    let mut denied = Vec::new();
    let mut submitted = Vec::new();
    for mut task in tasks {
        let kind = task["kind"].as_str().unwrap_or("work");
        let before = projects::effective_policy(&current["policy"], kind);
        let after = projects::effective_policy(&policy, kind);
        if before == after && mode == "future_attempts" {
            continue;
        }
        task["before_gates"] = before["required_gates"].clone();
        task["after_gates"] = after["required_gates"].clone();
        task["eligible_implementers"] = after["roles"]["implementer"]["providers"].clone();
        task["completion_contract"] = json!(if mode == "checkpoint_active" {
            "explicit_reconciliation_required"
        } else {
            "existing_round_preserved"
        });
        if task["status_category"] == "queued" {
            queued.push(task["task_id"].clone());
        }
        if task["current_manifest_id"].is_string() {
            submitted.push(json!({"task_id":task["task_id"],"key":task["key"],"title":task["title"],
                "manifest_id":task["current_manifest_id"],"reconciliation_required":mode=="checkpoint_active"}));
        }
        for role in ["coordinator", "implementer", "reviewer"] {
            let after = after["roles"][role]["providers"]
                .as_array()
                .ok_or(Error::Conflict)?;
            let removed: Vec<_> = before["roles"][role]["providers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|provider| !after.contains(provider))
                .collect();
            if !removed.is_empty() {
                denied.push(
                    json!({"task_id":task["task_id"],"key":task["key"],"title":task["title"],
                    "role":role,"denied_providers":removed,"eligible_providers":after}),
                );
            }
        }
        affected.push(task);
    }
    for round in &mut active {
        let effective =
            projects::effective_policy(&policy, round["task_kind"].as_str().unwrap_or("work"));
        let role = round["role"].as_str().ok_or(Error::Conflict)?;
        let revoked = round["provider"].is_string()
            && !effective["roles"][role]["providers"]
                .as_array()
                .is_some_and(|providers| providers.contains(&round["provider"]));
        round["authority_revoked"] = json!(revoked);
        round["acknowledgment_required"] = json!(mode == "checkpoint_active");
        round["external_process_stopped"] = json!(false);
    }
    let mut preview = json!({
        "project_id":project,"project_revision":current["revision"],"policy_revision":current["policy_revision"],
        "mode":mode,"policy":policy,"affected_tasks":affected,"queued_task_ids":queued,
        "denied_future_claims":denied,"active_rounds":active,"submitted_rounds":submitted,
        "warning":"Service revocation does not stop external processes or release filesystem reservations."
    });
    if serde_json::to_vec(&preview)
        .map_err(|_| Error::Conflict)?
        .len()
        > 110 * 1024
    {
        return Err(Fault::code("RESULT_TOO_LARGE"));
    }
    preview["digest"] = json!(Digest::canonical(&preview).map_err(|_| Error::Conflict)?);
    Ok(preview)
}

const MAX_PROJECTS: i64 = 2048;

impl IdentityService {
    /// Choose the exact admission capability from the issuer's own reservation.
    /// The subsequent journal write locks and rechecks that authority.
    pub async fn upload_commit_capability(
        &self,
        project: &str,
        issuer: &str,
        upload: Uuid,
    ) -> Result<&'static str, AuthError> {
        let (mut tx, _) = self.store.begin(Lane::Snapshot).await?;
        let import: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
               JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=u.issuer_id
             WHERE u.id=$1 AND o.project_id=$2 AND u.issuer_id=$3 AND g.revoked_at IS NULL
               AND o.kind='project_import' AND u.capability='import_preview')",
        )
        .bind(upload)
        .bind(project)
        .bind(issuer)
        .fetch_one(&mut *tx)
        .await.map_err(Error::from)?;
        tx.commit().await.map_err(Error::from)?;
        Ok(if import {
            "import_preview"
        } else {
            "attachment_add"
        })
    }
}

pub struct ActivityAuthority {
    identity: Arc<IdentityService>,
    access: String,
    audience: Audience,
}

impl ActivityAuthority {
    pub fn new(identity: Arc<IdentityService>, access: &str) -> Result<Self, AuthError> {
        Ok(Self {
            identity,
            access: access.to_owned(),
            audience: audience(access)?,
        })
    }
}

impl AuthorizeActivity for ActivityAuthority {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        request: ActivityRequest<'_>,
    ) -> Result<Coverage, Error> {
        let epoch =
            sqlx::query_scalar("SELECT authority_epoch::bigint FROM checklist.installation")
                .fetch_one(&mut *db)
                .await?;
        let subject = self
            .identity
            .check_access(db, &self.access, self.audience, epoch)
            .await?;
        let action = AgentAction {
            method: request.method,
            capability: if request.method == "events" {
                "project_list"
            } else {
                request.method
            },
            role: "worker",
            permission: Permission::Read,
        };
        let mut permitted = grants(db, &subject, request.project, Some(action)).await?;
        if request.method == "events" && self.audience == Audience::Agent && permitted.is_empty() {
            for role in ["reviewer", "orchestrator"] {
                permitted = grants(
                    db,
                    &subject,
                    request.project,
                    Some(AgentAction { role, ..action }),
                )
                .await?;
                if !permitted.is_empty() {
                    break;
                }
            }
        }
        if request.method == "events" && self.audience == Audience::Agent && permitted.is_empty() {
            return Err(Error::Unauthorized);
        }
        let designation = if self.audience == Audience::Agent {
            let mut designation = None;
            if let Some(current) = crate::communication::current_designation(db, &subject)
                .await
                .map_err(read_error)?
                && let Some((_, generation)) =
                    permitted.iter().find(|(id, _)| id == &current.home_project)
            {
                designation = Some((current.id, current.generation, *generation));
            }
            designation
        } else {
            None
        };
        Coverage::new(subject, permitted, designation)
    }
}

fn read_error(error: ReadError) -> Error {
    match error {
        ReadError::Auth(error) => error.into(),
        ReadError::Rule(_, _) => Error::Conflict,
    }
}

pub(super) fn audience(access: &str) -> Result<Audience, AuthError> {
    if access.starts_with("owner.access.") {
        Ok(Audience::Owner)
    } else if access.starts_with("agent.access.") {
        Ok(Audience::Agent)
    } else {
        Err(AuthError::Unauthenticated)
    }
}

pub(super) async fn grants(
    db: &mut PgConnection,
    subject: &Subject,
    project: Option<&str>,
    action: Option<AgentAction>,
) -> Result<Vec<(String, i64)>, Error> {
    let candidates: Vec<(String, i64)> = sqlx::query_as(
        "SELECT project_id::text,generation::bigint FROM checklist.project_grants
         WHERE issuer_id=$1 AND revoked_at IS NULL AND ($2::text IS NULL OR project_id=$2)
         ORDER BY project_id LIMIT $3",
    )
    .bind(&subject.id)
    .bind(project)
    .bind(MAX_PROJECTS + 1)
    .fetch_all(&mut *db)
    .await?;
    if candidates.len() > MAX_PROJECTS as usize {
        return Err(Error::Conflict);
    }
    if subject.audience() == Audience::Owner {
        if project.is_some() && candidates.is_empty() {
            return Err(Error::Unauthorized);
        }
        return Ok(candidates);
    }
    let action = action.ok_or(Error::Unauthorized)?;
    let mut permitted = Vec::new();
    for (id, generation) in candidates {
        match check_agent_project(
            db,
            subject,
            Scope::Project {
                id: &id,
                grant_generation: generation,
            },
            action,
        )
        .await
        {
            Ok(()) => permitted.push((id, generation)),
            Err(Error::Unauthorized) if project.is_none() => (),
            Err(error) => return Err(error),
        }
    }
    if project.is_some() && permitted.is_empty() {
        return Err(Error::Unauthorized);
    }
    Ok(permitted)
}

impl Store {
    pub async fn public_authority_epoch(&self) -> Result<i64, Error> {
        let (tx, installation) = self.begin(Lane::Read).await?;
        tx.commit().await?;
        Ok(installation.authority_epoch)
    }

    pub fn workspace_bootstrap<'a>(
        &'a self,
        authority: &'a ActivityAuthority,
        key: &'a CursorKey,
    ) -> futures_util::future::BoxFuture<'a, Result<(String, Value), Error>> {
        Box::pin(self.activity_bootstrap(authority, key, workspace_projects))
    }
}

async fn workspace_projects(db: &mut PgConnection, coverage: &Coverage) -> Result<Value, Error> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'project_id',id,'name',name,'revision',revision,
             'key_prefix',key_prefix,'archived',archived,'context_revision',context_revision)
         FROM checklist.projects WHERE id::text=ANY($1) AND NOT archived ORDER BY storage_order",
    )
    .bind(coverage.project_ids())
    .fetch_all(db)
    .await?;
    Ok(json!({"projects":rows}))
}

impl IdentityService {
    pub async fn approval_attachment(
        &self,
        access: &str,
        project: &str,
        request: &str,
        revision: i64,
    ) -> Result<Option<ApprovalAttachment>, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Owner).await?;
        grants(&mut tx, &subject, Some(project), None).await?;
        let candidate: Vec<ApprovalAttachment> = sqlx::query_as(
            "SELECT h.project_id::text AS project,h.task_id::text AS task,a.id::text AS attachment,
                    o.bucket,o.object_key AS key,o.size::bigint,o.sha256::bytea AS digest
             FROM checklist.human_requests h
             JOIN checklist.attachments a ON (a.project_id,a.task_id,a.id)=
                 (h.project_id,h.task_id,h.target_attachment_id)
             JOIN checklist.object_references r ON r.project_id=a.project_id AND r.ticket_id=a.task_id
                 AND r.ref_id=a.id AND r.ref_kind='attachment' AND r.representation='original' AND r.active
             JOIN checklist.objects o ON o.id=r.object_id
             WHERE h.project_id=$1 AND h.id=$2 AND h.revision=$3
               AND a.mode='managed' AND a.availability='available' AND NOT a.unlinked
               AND o.project_id=h.project_id AND o.ticket_id=h.task_id
               AND o.state='available' AND o.bucket_role='managed' AND o.provider_version IS NULL
               AND (a.sha256,a.size)=(o.sha256,o.size) AND h.target_digest=o.sha256
             LIMIT 2",
        )
        .bind(project)
        .bind(request)
        .bind(revision)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let exact: Result<[ApprovalAttachment; 1], _> = candidate.try_into();
        Ok(match exact {
            Ok([candidate]) => Some(candidate),
            Err(_) => None,
        })
    }

    pub(super) async fn scoped_snapshot(
        &self,
        access: &str,
        audience: Audience,
    ) -> Result<(Transaction<'static, Postgres>, Subject), AuthError> {
        let (mut tx, state) = self.store.begin(Lane::Snapshot).await?;
        let subject = self
            .check_access(&mut tx, access, audience, state.authority_epoch)
            .await?;
        Ok((tx, subject))
    }

    pub async fn orchestrator_projection(&self, access: &str) -> Result<ResourceView, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Owner).await?;
        let data: Option<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('revision',h.revision,'designation',
                    CASE WHEN d.id IS NULL THEN NULL ELSE jsonb_build_object(
                        'id',d.id,'session_id',d.session_id,'home_project_id',d.home_project_id,
                        'generation',d.generation,'session_generation',d.session_generation,
                        'label',s.details->>'label',
                        'active',COALESCE(s.state IN ('active','connected') AND s.ended_at IS NULL
                          AND s.authorization_generation=d.session_generation AND i.id IS NOT NULL,false))
                    END)
             FROM checklist.orchestrator_head h LEFT JOIN checklist.orchestrator_designations d
               ON d.id=h.current_designation_id AND d.current
             LEFT JOIN checklist.sessions s ON s.id=d.session_id
             LEFT JOIN checklist.issuer_bindings i ON i.id=s.id AND i.generation=d.session_generation AND i.revoked_at IS NULL",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let data = data.unwrap_or_else(|| json!({"revision":0,"designation":null}));
        let etag = resource_etag(
            &json!([
                self.store.identity().server_id,
                self.store.identity().incarnation,
                subject.epoch,
                subject.id,
                subject.generation
            ]),
            "checklist_orchestrator_get",
            None,
            &Value::Null,
            &data,
            None,
        )?;
        tx.commit().await?;
        Ok(ResourceView { data, etag })
    }

    /// A catalog projection never replaces authorization at dispatch.
    pub async fn agent_has_action(
        &self,
        access: &str,
        action: AgentAction,
    ) -> Result<bool, AuthError> {
        Ok(self
            .agent_catalog_permissions(access, &[vec![action]])
            .await?[0])
    }

    pub async fn agent_catalog_permissions(
        &self,
        access: &str,
        tools: &[Vec<AgentAction>],
    ) -> Result<Vec<bool>, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Agent).await?;
        let live = live_agent_actions(&mut tx, &subject, None).await?;
        tx.commit().await?;
        Ok(tools
            .iter()
            .map(|actions| {
                live.as_ref()
                    .is_some_and(|live| actions.iter().any(|action| live.permits(*action)))
            })
            .collect())
    }

    /// Select an admitted role for the exact project. Admission rechecks the
    /// returned action under lock before any mutation is performed.
    pub async fn agent_project_action(
        &self,
        access: &str,
        project: &str,
        actions: &[AgentAction],
    ) -> Result<AgentAction, AuthError> {
        Ok(self
            .authorize_project_actions(access, project, actions)
            .await?
            .1)
    }

    async fn authorize_project_actions(
        &self,
        access: &str,
        project: &str,
        actions: &[AgentAction],
    ) -> Result<(Subject, AgentAction, i64), AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Agent).await?;
        let live = live_agent_actions(&mut tx, &subject, Some(project))
            .await?
            .ok_or(Error::Unauthorized)?;
        let action = actions
            .iter()
            .copied()
            .find(|action| live.permits(*action))
            .ok_or(Error::Unauthorized)?;
        tx.commit().await?;
        Ok((subject, action, live.generation))
    }

    pub async fn communication_read(
        &self,
        access: &str,
        query: CommunicationRead<'_>,
    ) -> Result<CommunicationProjection, ReadError> {
        self.communication_read_bounded(access, query, None).await
    }

    pub async fn communication_read_bounded(
        &self,
        access: &str,
        query: CommunicationRead<'_>,
        inbox_budget: Option<crate::communication::InboxBudget>,
    ) -> Result<CommunicationProjection, ReadError> {
        use crate::communication as comm;
        let audience = audience(access)?;
        let (mut tx, subject) = self.scoped_snapshot(access, audience).await?;
        let projection = match query {
            CommunicationRead::Inbox(project) => {
                if audience != Audience::Agent {
                    return Err(Error::Unauthorized.into());
                }
                let eligible: Vec<_> = live_agent_actions(&mut tx, &subject, None)
                    .await?
                    .filter(|live| {
                        comm::pickup_actions("session_inbox")
                            .into_iter()
                            .any(|action| live.permits(action))
                    })
                    .map(|live| live.project)
                    .into_iter()
                    .collect();
                let current = if !eligible.is_empty() {
                    comm::current_designation(&mut tx, &subject).await?
                } else {
                    None
                };
                let designated =
                    current.is_some_and(|current| eligible.contains(&current.home_project));
                let result = if let Some(budget) = inbox_budget {
                    comm::bounded_inbox(
                        &mut tx,
                        &subject,
                        project,
                        &eligible,
                        designated,
                        Vec::new(),
                        budget,
                    )
                    .await?
                } else {
                    comm::inbox(
                        &mut tx,
                        &subject,
                        project,
                        &eligible,
                        designated,
                        Vec::new(),
                    )
                    .await?
                };
                CommunicationProjection::Raw(result)
            }
            CommunicationRead::Deliveries {
                project,
                message,
                task,
                triage,
            } => {
                grants(
                    &mut tx,
                    &subject,
                    Some(project),
                    Some(read_action("message_delivery_list")),
                )
                .await?;
                CommunicationProjection::Json(
                    comm::delivery_list(&mut tx, project, message, task, triage, &subject).await?,
                )
            }
            CommunicationRead::Request { project, request } => {
                grants(&mut tx, &subject, Some(project), None).await?;
                let data = comm::request_get(&mut tx, &subject, project, request).await?;
                CommunicationProjection::Json(
                    crate::owner_inbox::request_detail(&mut tx, data).await?,
                )
            }
            CommunicationRead::Received(query) => {
                let key = ring::hmac::sign(&self.key, b"checklist:received:cursor:v1");
                CommunicationProjection::View(
                    comm::received(&mut tx, &subject, query, key.as_ref())
                        .await?
                        .view,
                )
            }
        };
        tx.commit().await?;
        Ok(projection)
    }

    pub async fn received_body<P: Send>(
        &self,
        access: &str,
        session: &str,
        project: &str,
        message: &str,
        reserve: impl FnOnce(usize) -> Option<P> + Send,
    ) -> Result<(String, P), ReadError> {
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        let body = crate::communication::received_body(
            &mut tx, &subject, session, project, message, reserve,
        )
        .await?;
        tx.commit().await?;
        Ok(body)
    }

    pub async fn workflow_read(
        &self,
        access: &str,
        project: Option<&str>,
        method: &'static str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let archives = if let Some(project) = project
            && crate::review::source_workflow(method)
        {
            let action = AgentAction {
                role: "reviewer",
                ..read_action(method)
            };
            self.prepare_source_archives(access, project, method, args, Some(action), None)
                .await
        } else {
            super::source_archives::SourceArchives::default()
        };
        let result = self
            .workflow_read_with_archives(access, project, method, args, &archives.verified)
            .await;
        self.release_source_archives(archives).await;
        result
    }

    async fn workflow_read_with_archives(
        &self,
        access: &str,
        project: Option<&str>,
        method: &'static str,
        args: &Value,
        archives: &crate::review::Archives,
    ) -> Result<Value, ReadError> {
        let audience = audience(access)?;
        let owner = audience == Audience::Owner;
        let (mut tx, subject) = self.scoped_snapshot(access, audience).await?;
        let task_id = args["task_id"].as_str();
        let resolved;
        let project = match project {
            Some(project) => project,
            None if owner && method == "task_context" => {
                let rows: Vec<String> = sqlx::query_scalar(
                    "SELECT t.project_id::text FROM checklist.tickets t JOIN checklist.project_grants g
                      ON g.project_id=t.project_id AND g.issuer_id=$1 AND g.revoked_at IS NULL
                     WHERE t.id=$2 AND NOT t.purged ORDER BY t.project_id LIMIT 2",
                ).bind(&subject.id).bind(task_id.ok_or(Error::InvalidInput)?).fetch_all(&mut *tx).await?;
                resolved = match rows.as_slice() {
                    [only] => only.clone(),
                    [] => return Err(Error::NotFound.into()),
                    _ => return Err(Error::Conflict.into()),
                };
                &resolved
            }
            None => return Err(Error::InvalidInput.into()),
        };
        let action = match method {
            "review_context" | "review_prepare" | "review_batch_inputs" => AgentAction {
                role: "reviewer",
                ..read_action(method)
            },
            _ => read_action(method),
        };
        grants(&mut tx, &subject, Some(project), Some(action)).await?;
        let agent = || crate::authority::Subject::Agent {
            session: &subject.id,
            principal: &subject.principal,
            generation: subject.generation,
        };
        let data = match method {
            "task_context" => {
                let mut ticket = self
                    .store
                    .cached_ticket(&mut tx, project, task_id.ok_or(Error::InvalidInput)?)
                    .await?;
                let id = ticket["id"].as_str().ok_or(Error::Conflict)?.to_owned();
                let cursor = if owner {
                    crate::review::owner_direction_cursor(
                        &self.store,
                        &mut tx,
                        project,
                        &id,
                        &subject.principal,
                    )
                    .await?
                } else {
                    crate::review::mint_direction_cursor(
                        &self.store,
                        &mut tx,
                        project,
                        &id,
                        &agent(),
                    )
                    .await?
                };
                crate::native_handoff::project_ticket(&mut tx, project, &mut ticket).await?;
                let mut result =
                    json!({"task":ticket,"direction_cursor":cursor,"project_id":project});
                if owner {
                    result["owner_note_destination"] =
                        crate::communication::owner_note_destination(&mut tx, project, &id, true)
                            .await?;
                    result["task"]["t3"] =
                        crate::agents::t3::ticket_hint(&mut tx, self.t3_origin(), project, &id)
                            .await?;
                }
                result
            }
            "review_context" | "review_prepare" => {
                let request = args["review_request_id"]
                    .as_str()
                    .ok_or(Error::InvalidInput)?;
                if owner
                    && method == "review_context"
                    && args.as_object().is_some_and(|args| {
                        args.keys()
                            .all(|key| matches!(key.as_str(), "review_request_id" | "project_id"))
                    })
                {
                    crate::owner_inbox::review_context(
                        &self.store,
                        &mut tx,
                        project,
                        request,
                        &subject.principal,
                    )
                    .await?
                } else if owner {
                    let mut result = crate::review::owner_context_with_archives(
                        &mut tx,
                        project,
                        request,
                        args,
                        &subject.principal,
                        archives,
                    )
                    .await?;
                    if method == "review_prepare" {
                        result["mode"] = json!("copy_instruction");
                    }
                    result
                } else if method == "review_prepare" {
                    crate::review::prepare_review_with_archives(
                        &mut tx,
                        project,
                        args,
                        &agent(),
                        archives,
                    )
                    .await?
                } else {
                    crate::review::context_with_archives(
                        &mut tx,
                        project,
                        request,
                        args,
                        &agent(),
                        archives,
                    )
                    .await?
                }
            }
            "review_request_get" => {
                crate::review::request_view(
                    &mut tx,
                    project,
                    args["review_request_id"]
                        .as_str()
                        .ok_or(Error::InvalidInput)?,
                )
                .await?
            }
            "batch_list" | "batch_get" | "review_batch_inputs" => {
                if owner {
                    crate::review::batches::owner_projection(&mut tx, project, method, args).await?
                } else {
                    crate::review::batches::read_with_archives(
                        &mut tx,
                        project,
                        method,
                        args,
                        agent(),
                        archives,
                    )
                    .await?
                }
            }
            _ => return Err(Error::NotFound.into()),
        };
        tx.commit().await?;
        Ok(data)
    }

    /// Resolve only the caller's canonical journal row. The resulting
    /// method and scope select the authorization used to read the receipt.
    pub async fn receipt_address(
        &self,
        access: &str,
        locator: ReceiptLocator,
    ) -> Result<ReceiptAddress, AuthError> {
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        let address = match locator {
            ReceiptLocator::Command(id) => sqlx::query_as(
                "SELECT method,project_id::text AS project,command_id::text,
                      (SELECT o.id FROM checklist.operations o WHERE o.principal=c.principal
                        AND o.command_id=c.command_id AND o.project_id IS NOT DISTINCT FROM c.project_id) AS operation_id
                 FROM checklist.commands c WHERE principal=$1 AND command_id=$2 AND method IS NOT NULL",
            ).bind(&subject.principal).bind(id.to_string()).fetch_optional(&mut *tx).await?,
            ReceiptLocator::Operation(id) => sqlx::query_as(
                "SELECT method,project_id::text AS project,command_id::text,id AS operation_id
                 FROM checklist.operations WHERE principal=$1 AND id=$2",
            ).bind(&subject.principal).bind(id).fetch_optional(&mut *tx).await?,
        };
        tx.commit().await?;
        address.ok_or_else(|| Error::NotFound.into())
    }

    pub async fn hydrate_bound_receipt(
        &self,
        access: &str,
        address: &ReceiptAddress,
        action: Option<AgentAction>,
        receipt: &mut crate::admission::Receipt,
    ) -> Result<Option<&'static str>, AuthError> {
        use crate::admission::{Operation, OperationState, ReceiptBody, ReceiptOutcome, Terminal};
        if receipt.command_id != address.command_id {
            return Err(Error::Conflict.into());
        }
        let (mut tx, subject) = self.scoped_snapshot(access, audience(access)?).await?;
        lock_receipt_removal(&mut tx, address.project.as_deref()).await?;
        if subject.audience == Audience::Agent
            && let (Some(project), Some(action)) = (address.project.as_deref(), action)
            && action.method == address.method
            && designated_request_method(action.method)
        {
            let observed = super::owner::agent_scope(&mut tx, &subject, project, action).await?;
            let scope = observed.bind(project, action.method);
            check_agent_project(&mut tx, &subject, scope.grant_scope(), action).await?;
            scope
                .check_designation(
                    &mut tx,
                    subject.caller(),
                    Access::Receipt {
                        method: action.method,
                    },
                )
                .await?;
        } else {
            grants(&mut tx, &subject, address.project.as_deref(), action).await?;
        }
        if subject.audience == Audience::Owner {
            self.check_original_device(&mut tx, &subject, address.command_id.parse()?)
                .await?;
        }
        crate::media_decisions::check_deletion_projection(
            &mut tx,
            &subject.principal,
            &address.command_id,
        )
        .await?;
        if address.method == "media_round_delete"
            && let ReceiptOutcome::Operation(operation) = &receipt.outcome
            && matches!(
                operation.state,
                OperationState::Queued | OperationState::Running
            )
        {
            let waiting = deletion_wait(
                &mut tx,
                operation.id,
                address.project.as_deref().ok_or(Error::Conflict)?,
            )
            .await?;
            tx.commit().await?;
            return Ok(waiting);
        }
        let body = match &mut receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(body))
            | ReceiptOutcome::Operation(Operation {
                state: OperationState::Succeeded(body),
                ..
            }) => Some(body),
            ReceiptOutcome::Terminal(Terminal::Failure { body, .. })
            | ReceiptOutcome::Operation(Operation {
                state: OperationState::Failed(Terminal::Failure { body, .. }),
                ..
            }) => body.as_mut(),
            _ => None,
        };
        if let Some(body) = body {
            if let ReceiptBody::Payload(payload) = *body {
                let current: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT FROM checklist.commands c
                     WHERE c.principal=$1 AND c.project_id IS NOT DISTINCT FROM $3 AND c.payload_id=$5
                       AND c.state IN ('succeeded','failed')
                       AND ((c.command_id=$2 AND c.method=$4) OR EXISTS(
                            SELECT FROM checklist.operations o WHERE o.id=$6 AND o.principal=c.principal
                              AND o.command_id=$2 AND o.project_id IS NOT DISTINCT FROM c.project_id
                              AND o.method=$4 AND o.error_command_id=c.command_id AND o.state='failed'))
                       AND (c.replay_until IS NULL OR c.replay_until > clock_timestamp() OR c.protected_refcount>0))",
                ).bind(&subject.principal).bind(&address.command_id).bind(&address.project)
                    .bind(&address.method).bind(payload).bind(address.operation_id)
                    .fetch_one(&mut *tx).await?;
                if !current {
                    return Err(Error::ResultExpired.into());
                }
                *body = ReceiptBody::Inline(
                    crate::projects::read_receipt_payload(&mut tx, payload).await?,
                );
            }
            if let (ReceiptBody::Inline(data), Some(project)) = (body, address.project.as_deref()) {
                match address.method.as_str() {
                    "media_round_delete" => {
                        *data = crate::media_decisions::project_deletion_result(
                            &mut tx,
                            project,
                            std::mem::take(data),
                        )
                        .await
                        .map_err(|error| match error {
                            crate::media_decisions::Fault::Auth(error) => error,
                            crate::media_decisions::Fault::Rule(..) => Error::ResultExpired.into(),
                        })?;
                    }
                    "task_purge" => project_purge_receipt(&mut tx, project, data).await?,
                    _ => (),
                }
            }
        }
        tx.commit().await?;
        Ok(None)
    }

    pub async fn raw_bound_message(
        &self,
        access: &str,
        project: Option<&str>,
        receipt: &crate::admission::Receipt,
    ) -> Result<Option<Box<serde_json::value::RawValue>>, AuthError> {
        use crate::admission::{ReceiptBody, ReceiptOutcome, Terminal};
        let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(payload))) =
            &receipt.outcome
        else {
            return Ok(None);
        };
        let project = project
            .ok_or_else(|| Error::receipt_unavailable(&receipt.command_id, Error::InvalidInput))?;
        self.read_bound_message(access, project, &receipt.command_id, *payload)
            .await
            .map(Some)
            .map_err(|error| match error {
                AuthError::Store(Error::ResultExpired) => error,
                error => Error::receipt_unavailable(&receipt.command_id, error.into()).into(),
            })
    }

    async fn read_bound_message(
        &self,
        access: &str,
        project: &str,
        command_id: &str,
        payload: Uuid,
    ) -> Result<Box<serde_json::value::RawValue>, AuthError> {
        let audience = audience(access)?;
        let (mut tx, subject) = self.scoped_snapshot(access, audience).await?;
        lock_receipt_removal(&mut tx, Some(project)).await?;
        crate::media_decisions::check_deletion_projection(&mut tx, &subject.principal, command_id)
            .await?;
        grants(
            &mut tx,
            &subject,
            Some(project),
            Some(AgentAction {
                method: "message_send",
                capability: "message_send",
                role: "worker",
                permission: Permission::Write,
            }),
        )
        .await?;
        if audience == Audience::Owner {
            self.check_original_device(&mut tx, &subject, command_id.parse()?)
                .await?;
        }
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.commands WHERE principal=$1 AND command_id=$2
               AND project_id=$3 AND method='message_send' AND state='succeeded' AND payload_id=$4
               AND (protected_refcount>0 OR replay_until>clock_timestamp()))",
        )
        .bind(&subject.principal)
        .bind(command_id)
        .bind(project)
        .bind(payload)
        .fetch_one(&mut *tx)
        .await?;
        if !valid {
            return Err(Error::ResultExpired.into());
        }
        let body = crate::projects::read_raw_receipt_payload(&mut tx, payload).await?;
        tx.commit().await?;
        Ok(body)
    }
}

struct LiveAgentActions {
    project: String,
    generation: i64,
    permission: String,
    roles: Value,
    capabilities: [Value; 4],
}

fn contains_capability(values: &Value, name: &str) -> bool {
    values.get(name).is_some()
        || values
            .as_array()
            .is_some_and(|values| values.iter().any(|value| value == name))
}

impl LiveAgentActions {
    fn permits(&self, action: AgentAction) -> bool {
        contains_capability(&self.roles, action.role)
            && super::broker::workspace_permits(&self.permission, action.permission)
            && self
                .capabilities
                .iter()
                .all(|caps| contains_capability(caps, action.capability))
    }
}

async fn live_agent_actions(
    db: &mut PgConnection,
    subject: &Subject,
    project: Option<&str>,
) -> Result<Option<LiveAgentActions>, Error> {
    // scoped_snapshot already verified this session's exact live broker binding
    // in this transaction. Load the intersections once for the whole catalog.
    #[derive(sqlx::FromRow)]
    struct Grants {
        project: String,
        generation: i64,
        permission: String,
        roles: Value,
        attested: Value,
        agent: Value,
        workspace: Value,
        machine: Value,
    }
    let row: Option<Grants> = sqlx::query_as(
        "SELECT w.project_id::text AS project,g.generation::bigint,w.permission,b.attestation->'roles' AS roles,
            b.attestation->'capabilities' AS attested,g.capabilities AS agent,
            wc.capabilities AS workspace,m.capabilities AS machine
         FROM checklist.identity_broker_sessions b JOIN checklist.workspace_grants w ON w.id=b.workspace_id
         JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
         JOIN checklist.project_grants g ON g.project_id=w.project_id AND g.workspace_id=w.id
         JOIN checklist.project_grants m ON m.project_id=w.project_id AND m.issuer_id=w.machine_id
         WHERE b.session_id=$1 AND g.issuer_id=b.session_id AND ($2::text IS NULL OR w.project_id=$2)
           AND g.revoked_at IS NULL AND w.revoked_at IS NULL AND m.revoked_at IS NULL",
    )
    .bind(&subject.id).bind(project).fetch_optional(db).await?;
    Ok(row.map(|row| LiveAgentActions {
        project: row.project,
        generation: row.generation,
        permission: row.permission,
        roles: row.roles,
        capabilities: [row.attested, row.agent, row.workspace, row.machine],
    }))
}

fn read_action(method: &'static str) -> AgentAction {
    AgentAction {
        method,
        capability: method,
        role: "worker",
        permission: Permission::Read,
    }
}

pub enum CommunicationRead<'a> {
    Inbox(Option<&'a str>),
    Deliveries {
        project: &'a str,
        message: &'a str,
        task: Option<&'a str>,
        triage: Option<&'a str>,
    },
    Request {
        project: &'a str,
        request: &'a str,
    },
    Received(crate::communication::ReceivedQuery<'a>),
}

#[derive(Clone, sqlx::FromRow)]
pub struct ApprovalAttachment {
    pub project: String,
    pub task: String,
    pub attachment: String,
    pub bucket: String,
    pub key: String,
    pub size: i64,
    pub digest: Vec<u8>,
}

impl ApprovalAttachment {
    pub fn inspected(&self) -> crate::communication::InspectedAttachment<'_> {
        crate::communication::InspectedAttachment {
            project: &self.project,
            task: &self.task,
            attachment: &self.attachment,
            digest: &self.digest,
        }
    }
}

pub enum CommunicationProjection {
    Json(Value),
    Raw(Box<serde_json::value::RawValue>),
    View(ResourceView),
}

#[derive(Clone, Copy)]
pub enum ReceiptLocator {
    Command(crate::admission::CommandId),
    Operation(Uuid),
}

async fn lock_receipt_removal(db: &mut PgConnection, project: Option<&str>) -> Result<(), Error> {
    sqlx::query_scalar::<_, i64>("SELECT epoch FROM checklist.store_removal_fence FOR SHARE")
        .fetch_one(&mut *db)
        .await?;
    if let Some(project) = project {
        sqlx::query_scalar::<_, i64>(
            "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE",
        )
        .bind(project)
        .fetch_one(db)
        .await?;
    }
    Ok(())
}

async fn deletion_wait(
    db: &mut PgConnection,
    operation: Uuid,
    project: &str,
) -> Result<Option<&'static str>, Error> {
    let (import, head): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT FROM checklist.storage_jobs WHERE project_id=$2 AND cause='media_round_delete'
             AND state IN ('preparing','deleting') AND summary->>'operation'=$1::uuid::text AND summary->>'phase'='recovery'),
           EXISTS(SELECT FROM checklist.operations h JOIN checklist.operations o ON o.id=$1
             WHERE h.project_id=$2 AND h.method='media_round_delete' AND h.state IN ('queued','running')
             AND (h.created_at,h.id)<(o.created_at,o.id))",
    ).bind(operation).bind(project).fetch_one(db).await?;
    Ok(if import {
        Some("media_import_recovery")
    } else if head {
        Some("media_deletion_project_head")
    } else {
        None
    })
}

async fn project_purge_receipt(
    db: &mut PgConnection,
    project: &str,
    data: &mut Value,
) -> Result<(), Error> {
    let Some(id) = data["byte_deletion_receipt_id"].as_str() else {
        return Ok(());
    };
    let task = data["task"]["id"].as_str().ok_or(Error::Conflict)?;
    let current: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'state',state,'cause',cause,'revision',revision,
              'project_id',project_id,'task_id',task_id,'not_before',details->'not_before',
              'selected_logical_original_bytes',selected_bytes,'retained_bytes',retained_bytes,
              'cleared_bytes',cleared_bytes,'summary',summary)
          FROM checklist.storage_jobs WHERE project_id=$1 AND id=$2 AND task_id=$3 AND cause='task_purge'",
    ).bind(project).bind(id).bind(task).fetch_optional(db).await?.ok_or(Error::ResultExpired)?;
    data["managed_bytes_action"] = json!(if matches!(
        current["state"].as_str(),
        Some("queued" | "running")
    ) {
        "pending"
    } else {
        "completed"
    });
    data["byte_deletion"] = current;
    Ok(())
}

#[derive(sqlx::FromRow)]
pub struct ReceiptAddress {
    pub method: String,
    pub project: Option<String>,
    pub command_id: String,
    pub operation_id: Option<Uuid>,
}
