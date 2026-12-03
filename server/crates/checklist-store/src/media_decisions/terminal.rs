use super::{Fault, Record, array, get, item, media, rework, timestamp};
use crate::{
    Error,
    admission::TransactionWork,
    events::EventDraft,
    queues::{Job, enqueue_job},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::future::Future;
use time::OffsetDateTime;
use uuid::Uuid;

pub(super) const JOB_KIND: &str = "media_terminal_warning";
pub(super) const PAGE_SIZE: i64 = 8;

pub trait TerminalMediaNotes {
    fn current(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
    ) -> impl Future<Output = Result<Option<Value>, Fault>> + Send;

    /// An absent or stale receiving grant means saved for pickup.
    fn append(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
        body: &str,
        fence: Option<&Value>,
    ) -> impl Future<Output = Result<TransactionWork<String>, Fault>> + Send;
}

#[derive(Deserialize, Serialize)]
pub(super) struct Trigger {
    task: String,
    key: String,
    reason: Option<String>,
    fence: Option<Value>,
    grant_revision: i64,
    after: String,
    round: Option<Progress>,
}

#[derive(Deserialize, Serialize)]
struct Progress {
    id: String,
    revision: i64,
    phase: Phase,
}

#[derive(Deserialize, Serialize)]
enum Phase {
    Named { after: String },
    Draft { after: String, pending: i64 },
    Manifest { ordinal: u64, pending: i64 },
    CloseManifest { ordinal: u64 },
    Recipients { after: String, body: String },
}

/// Run after the terminal status/disposition update and before Triage exit.
/// The project fence protects one immutable trigger and its pre-exit route.
pub async fn ticket_terminated(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    notes: &impl TerminalMediaNotes,
) -> Result<Vec<EventDraft>, Fault> {
    crate::projects::lock_project_work(db, project).await?;
    let status: Option<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT t.key::text,CASE WHEN t.details->>'disposition'='superseded' THEN 'superseded'
                                ELSE s.category END,t.revision::bigint,
                COALESCE((SELECT revision FROM checklist.media_terminal_grant_epoch WHERE project_id=$1),0)
         FROM checklist.tickets t JOIN checklist.statuses s
           ON (s.project_id,s.id)=(t.project_id,t.status_id)
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged
           AND EXISTS (SELECT FROM checklist.media_terminal_links l WHERE l.project_id=$1
                       AND l.task_id=$2 AND l.unlinked_at IS NULL)",
    )
    .bind(project)
    .bind(task)
    .fetch_optional(&mut *db)
    .await?;
    let Some((key, status, revision, grant_revision)) = status else {
        return Ok(Vec::new());
    };
    let reason = match status.as_str() {
        "done" | "completed" => None,
        "canceled" | "cancelled" => Some("canceled".into()),
        "superseded" => Some("superseded".into()),
        _ => return Ok(Vec::new()),
    };
    let id = checklist_domain::identity::Digest::canonical(&(project, task, revision))
        .map_err(Error::from)?
        .to_string();
    let trigger = Trigger {
        task: task.into(),
        key,
        reason,
        fence: notes.current(db, project, task).await?,
        grant_revision,
        after: String::new(),
        round: None,
    };
    let inserted = sqlx::query(
        "INSERT INTO checklist.internal_receipts
            (id,project_id,family,revision,subject_id,state,created_at,details)
         VALUES($1,$2,'media_terminal_trigger',1,$3,'pending',clock_timestamp(),$4)
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(&id)
    .bind(project)
    .bind(task)
    .bind(json!(trigger))
    .execute(&mut *db)
    .await?;
    if inserted.rows_affected() == 1 {
        enqueue_job(
            db,
            &Job {
                kind: JOB_KIND,
                dedupe_key: &id,
                project_id: Some(project),
                machine_id: None,
                target_id: &id,
                target_generation: None,
            },
        )
        .await?;
        sqlx::query("SELECT pg_notify('checklist_jobs','')")
            .execute(db)
            .await?;
    }
    Ok(Vec::new())
}

impl Trigger {
    pub(super) async fn step(
        &mut self,
        db: &mut PgConnection,
        project: &str,
        cutoff: OffsetDateTime,
        notes: &impl TerminalMediaNotes,
        id: &str,
    ) -> Result<(Vec<EventDraft>, bool), Fault> {
        let Some(mut progress) = self.round.take() else {
            let round: Option<String> = sqlx::query_scalar(
                "SELECT l.round_id FROM checklist.media_terminal_links l
                 WHERE l.project_id=$1 AND l.task_id=$2 AND l.round_id>$3
                   AND l.linked_at<=$4 AND (l.unlinked_at IS NULL OR l.unlinked_at>$4)
                 ORDER BY l.round_id LIMIT 1",
            )
            .bind(project)
            .bind(&self.task)
            .bind(&self.after)
            .bind(cutoff)
            .fetch_optional(&mut *db)
            .await?;
            let Some(round) = round else {
                return Ok((Vec::new(), true));
            };
            self.after.clone_from(&round);
            let revision: Option<i64> = sqlx::query_scalar(
                "SELECT revision::bigint FROM checklist.media_records WHERE project_id=$1
                 AND id=$2 AND family='media_round' AND state IN ('draft','open','closed','canceled')",
            )
            .bind(project)
            .bind(&round)
            .fetch_optional(db)
            .await?;
            if let Some(revision) = revision {
                self.round = Some(Progress {
                    id: round,
                    revision,
                    phase: Phase::Named {
                        after: String::new(),
                    },
                });
            }
            return Ok((Vec::new(), false));
        };

        let round = match get(db, project, media::ROUND, &json!(progress.id)).await {
            Ok(round) => Some(round),
            Err(Fault::Auth(crate::identity::AuthError::Store(Error::NotFound))) => None,
            Err(error) => return Err(error),
        };
        let mut events = Vec::new();
        if let Phase::Recipients { after, body } = progress.phase {
            let recipients = named_page(db, project, &progress.id, cutoff, &after).await?;
            for task in &recipients {
                if self.reason.is_none()
                    && round.as_ref().is_some_and(|round| {
                        super::warning_dispatch::legacy_warnings(round)
                            .iter()
                            .any(|warning| {
                                warning["task_id"] == *task && warning["stage"] == "all_named_done"
                            })
                    })
                {
                    continue;
                }
                let fence = self
                    .recipient_fence(db, project, round.as_ref(), task, cutoff)
                    .await?;
                super::warning_dispatch::dispatch_recipient(
                    db,
                    notes,
                    super::warning_dispatch::Warning {
                        project,
                        round: &progress.id,
                        task,
                        trigger: self.reason.as_ref().map(|_| self.task.as_str()),
                        body: &body,
                        fence: fence.as_ref(),
                    },
                    &mut events,
                )
                .await?;
            }
            if let Some(last) = recipients.last() {
                self.round = Some(Progress {
                    phase: Phase::Recipients {
                        after: last.clone(),
                        body,
                    },
                    ..progress
                });
            }
            return Ok((events, false));
        }
        let Some(mut round) = round else {
            return Ok((Vec::new(), false));
        };
        let state = round.body["state"].as_str();
        if !matches!(state, Some("draft" | "open" | "closed" | "canceled")) {
            return Ok((Vec::new(), false));
        }
        if progress.revision != round.revision() {
            // The authoring head moved. Rebase the scan before acting on it.
            progress.phase = Phase::Named {
                after: String::new(),
            };
            progress.revision = round.revision();
        }
        let phase = match progress.phase {
            Phase::Named { after } => {
                if let Some(reason) = &self.reason {
                    if matches!(state, Some("draft" | "open"))
                        && !array(&round.body["terminal_task_warnings"])
                            .iter()
                            .any(|warning| warning["task_id"] == self.task)
                    {
                        let title = round.body["title"].as_str().unwrap_or("Media round");
                        Some(self.warning(&round, &mut events, format!(
                            "{title} stays open because linked ticket {} is {reason}; change its ticket links or cancel and archive the round.",
                            self.key
                        )))
                    } else {
                        None
                    }
                } else {
                    let named = named_page(db, project, &progress.id, cutoff, &after).await?;
                    if !all_done(db, project, &named, cutoff).await? {
                        None
                    } else if let Some(last) = named.last() {
                        Some(Phase::Named {
                            after: last.clone(),
                        })
                    } else if state == Some("open") {
                        Some(Phase::Manifest {
                            ordinal: 0,
                            pending: 0,
                        })
                    } else if state == Some("draft") {
                        Some(Phase::Draft {
                            after: String::new(),
                            pending: 0,
                        })
                    } else {
                        self.archive(db, &mut round, &mut events).await?;
                        None
                    }
                }
            }
            Phase::Draft { after, pending } => {
                let rows: Vec<String> = sqlx::query_scalar(
                    "SELECT id::text FROM checklist.media_records
                     WHERE project_id=$1 AND round_id=$2 AND family='media_item' AND id>$3
                     ORDER BY id LIMIT $4",
                )
                .bind(project)
                .bind(&progress.id)
                .bind(after)
                .bind(PAGE_SIZE)
                .fetch_all(&mut *db)
                .await?;
                if let Some(last) = rows.last() {
                    Some(Phase::Draft {
                        after: last.clone(),
                        pending: pending + rows.len() as i64,
                    })
                } else if pending > 0 {
                    Some(self.pending_warning(&round, &mut events, pending))
                } else {
                    round.body["cancellation_reason"] = json!(format!(
                        "Linked task {} is Done; empty Draft has no published manifest.",
                        self.task
                    ));
                    round.body["canceled_by"] = system_actor(&self.task);
                    self.archive(db, &mut round, &mut events).await?;
                    None
                }
            }
            Phase::Manifest {
                ordinal,
                mut pending,
            } => {
                let manifest =
                    get(db, project, media::MANIFEST, &round.body["manifest_id"]).await?;
                if let Some(members) =
                    media::manifest::manifest_member_page(db, &manifest, ordinal).await?
                {
                    pending += pending_members(db, &round, members).await?;
                    Some(Phase::Manifest {
                        ordinal: ordinal + 1,
                        pending,
                    })
                } else if pending > 0 {
                    Some(self.pending_warning(&round, &mut events, pending))
                } else {
                    Some(Phase::CloseManifest { ordinal: 0 })
                }
            }
            Phase::CloseManifest { ordinal } => {
                let manifest =
                    get(db, project, media::MANIFEST, &round.body["manifest_id"]).await?;
                let actor = system_actor(&self.task);
                if let Some(members) =
                    media::manifest::manifest_member_page(db, &manifest, ordinal).await?
                {
                    let references = array(&round.body["record_references"]).len();
                    rework::terminal_finish_page(
                        db,
                        &mut round,
                        &manifest,
                        members,
                        rework::TerminalPage {
                            trigger: id,
                            ordinal,
                            task: &self.task,
                            actor: &actor,
                        },
                    )
                    .await?;
                    if array(&round.body["record_references"]).len() != references {
                        media::replace_head(db, &mut round).await?;
                        progress.revision = round.revision();
                    }
                    Some(Phase::CloseManifest {
                        ordinal: ordinal + 1,
                    })
                } else {
                    rework::terminal_finish(db, &mut round, &manifest, &actor, id).await?;
                    self.archive(db, &mut round, &mut events).await?;
                    None
                }
            }
            Phase::Recipients { .. } => return Err(Error::Conflict.into()),
        };
        if let Some(phase) = phase {
            self.round = Some(Progress { phase, ..progress });
        }
        Ok((events, false))
    }

    fn pending_warning(&self, round: &Record, events: &mut Vec<EventDraft>, pending: i64) -> Phase {
        let title = round.body["title"].as_str().unwrap_or("Media round");
        self.warning(
            round,
            events,
            format!("{title} has {pending} undecided items; it stays open"),
        )
    }

    fn warning(&self, round: &Record, events: &mut Vec<EventDraft>, body: String) -> Phase {
        events.push(self.event(round));
        Phase::Recipients {
            after: String::new(),
            body,
        }
    }

    async fn archive(
        &self,
        db: &mut PgConnection,
        round: &mut Record,
        events: &mut Vec<EventDraft>,
    ) -> Result<(), Fault> {
        round.body["state"] = json!("archived");
        round.body["archived_by"] = system_actor(&self.task);
        media::replace_head(db, round).await?;
        events.push(self.event(round));
        Ok(())
    }

    fn event(&self, round: &Record) -> EventDraft {
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(round.project().into()),
            entity_id: Some(round.id().into()),
            actor: "system".into(),
            kind: "media_round_linked_ticket_terminal".into(),
            entity_kind: Some("media_round".into()),
            entity_revision: Some(round.revision()),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: None,
            payload: json!({"task_id":self.task,"state":round.body["state"]}),
        }
    }

    async fn recipient_fence(
        &self,
        db: &mut PgConnection,
        project: &str,
        round: Option<&Record>,
        task: &str,
        cutoff: OffsetDateTime,
    ) -> Result<Option<Value>, Fault> {
        if task == self.task && self.fence.is_some() {
            return Ok(self.fence.clone());
        }
        let live = sqlx::query_scalar::<_, Option<Value>>(include_str!("warning_dispatch.sql"))
            .bind(project)
            .bind(task)
            .bind(cutoff)
            .bind(self.grant_revision)
            .fetch_optional(&mut *db)
            .await?;
        if let Some(fence) = live {
            return Ok(fence);
        }
        let former = sqlx::query_scalar(
            "SELECT details->'fence' FROM checklist.internal_receipts
             WHERE project_id=$1 AND subject_id=$2 AND family='media_terminal_trigger'
               AND created_at<=$3 AND jsonb_typeof(details->'fence')='object'
             ORDER BY created_at DESC,id LIMIT 1",
        )
        .bind(project)
        .bind(task)
        .bind(cutoff)
        .fetch_optional(&mut *db)
        .await?;
        let Some(round) = round else {
            return Ok(former);
        };
        let stored = former.or_else(|| {
            round.body["done_task_orchestrators"][task]
                .as_object()
                .map(|m| json!(m))
        });
        let legacy = super::warning_dispatch::legacy_warnings(round)
            .iter()
            .rev()
            .find(|warning| warning["task_id"] == task && warning["message_id"].is_string())
            .and_then(|warning| warning["message_id"].as_str());
        let (None, Some(message)) = (&stored, legacy) else {
            return Ok(stored);
        };
        Ok(sqlx::query_scalar(
            "SELECT jsonb_build_object('project',m.project_id,'task',m.task_id,
                'session',d.recipient_session_id,'generation',d.recipient_generation,
                'grant',d.details->'recipient_grant','triage',d.details->>'triage_id')
             FROM checklist.messages m JOIN checklist.deliveries d
               ON (d.project_id,d.message_id)=(m.project_id,m.id)
             WHERE m.project_id=$1 AND m.id=$2 AND m.task_id=$3
               AND m.origin='system' AND m.author_kind='system'
               AND d.recipient_role='triage_orchestrator'
               AND jsonb_typeof(d.details->'recipient_grant')='object'
               AND jsonb_typeof(d.details->'triage_id')='string'
             ORDER BY d.storage_order DESC LIMIT 1",
        )
        .bind(project)
        .bind(message)
        .bind(task)
        .fetch_optional(db)
        .await?)
    }
}

async fn named_page(
    db: &mut PgConnection,
    project: &str,
    round: &str,
    cutoff: OffsetDateTime,
    after: &str,
) -> Result<Vec<String>, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT task_id FROM checklist.media_terminal_links
         WHERE project_id=$1 AND round_id=$2 AND task_id>$3 AND linked_at<=$4
           AND (unlinked_at IS NULL OR unlinked_at>$4)
         ORDER BY task_id LIMIT $5",
    )
    .bind(project)
    .bind(round)
    .bind(after)
    .bind(cutoff)
    .bind(PAGE_SIZE)
    .fetch_all(db)
    .await?)
}

async fn all_done(
    db: &mut PgConnection,
    project: &str,
    named: &[String],
    cutoff: OffsetDateTime,
) -> Result<bool, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT NOT EXISTS (
           SELECT FROM unnest($2::text[]) AS n(id)
           WHERE NOT EXISTS (
             SELECT FROM checklist.tickets t JOIN checklist.statuses s
               ON (s.project_id,s.id)=(t.project_id,t.status_id)
             WHERE t.project_id=$1 AND t.id=n.id AND s.category IN ('done','completed')
               AND NOT t.purged AND NOT t.trashed
               AND t.details->>'disposition' IS DISTINCT FROM 'superseded'
               AND NOT EXISTS (
                 SELECT FROM checklist.internal_receipts e WHERE e.project_id=t.project_id
                   AND e.subject_id=t.id AND e.family='media_terminal_trigger' AND e.created_at>$3)))",
    )
    .bind(project)
    .bind(named)
    .bind(cutoff)
    .fetch_one(db)
    .await?)
}

async fn pending_members(
    db: &mut PgConnection,
    round: &Record,
    members: Vec<Value>,
) -> Result<i64, Fault> {
    let mut pending = 0;
    for member in members {
        let item = item(db, round, &member["item_id"]).await?;
        if item.body["last_decision_id"].is_string() {
            let decision = get(
                db,
                round.project(),
                super::DECISION,
                &item.body["last_decision_id"],
            )
            .await?;
            pending += i64::from(
                decision.body["review_basis_signature"] != member["review_basis_signature"]
                    || !matches!(
                        decision.body["disposition"].as_str(),
                        Some("accepted" | "excluded" | "changes_requested" | "needs_look")
                    ),
            );
        } else {
            pending += 1;
        }
    }
    Ok(pending)
}

fn system_actor(task: &str) -> Value {
    json!({"actor":"system","actor_kind":"system","origin":"system","at":timestamp(),"reason":task,"task_id":task})
}
