use super::{PAGE_SIZE, Phase, Progress, TerminalMediaNotes, Trigger};
use crate::engine::{
    DECISION, Fault, Record, array, get, item, media, timestamp, warning_dispatch,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_events::EventDraft;
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

mod phases;
use phases::{DraftPage, ManifestPage, RecipientPage, RoundRun};

impl Trigger {
    pub async fn step(
        &mut self,
        db: &mut PgConnection,
        project: &str,
        cutoff: OffsetDateTime,
        notes: &impl TerminalMediaNotes,
        id: &str,
    ) -> Result<(Vec<EventDraft>, bool), Fault> {
        let Some(progress) = self.round.take() else {
            let complete = self.next_round(db, project, cutoff).await?;
            return Ok((Vec::new(), complete));
        };
        let round = match get(db, project, media::ROUND, &json!(progress.id)).await {
            Ok(round) => Some(round),
            Err(Fault::Auth(AuthError::Store(Error::NotFound))) => None,
            Err(error) => return Err(error),
        };
        if let Phase::Recipients { after, body } = progress.phase {
            let run = RoundRun {
                project,
                round: &progress.id,
                cutoff,
                trigger: id,
            };
            let next = self
                .notify_page(
                    db,
                    round.as_ref(),
                    run,
                    notes,
                    RecipientPage {
                        after: &after,
                        body: &body,
                    },
                )
                .await?;
            if let Some(last) = next.last {
                self.round = Some(Progress {
                    phase: Phase::Recipients { after: last, body },
                    ..progress
                });
            }
            return Ok((next.events, false));
        }
        let Some(round) = round else {
            return Ok((Vec::new(), false));
        };
        self.advance_progress(db, (project, cutoff, id), round, progress)
            .await
    }

    async fn advance_progress(
        &mut self,
        db: &mut PgConnection,
        coordinates: (&str, OffsetDateTime, &str),
        mut round: Record,
        mut progress: Progress,
    ) -> Result<(Vec<EventDraft>, bool), Fault> {
        let (project, cutoff, id) = coordinates;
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
        let run = RoundRun {
            project,
            round: &progress.id,
            cutoff,
            trigger: id,
        };
        let mut events = Vec::new();
        let phase = self
            .advance_round(db, &mut round, run, progress.phase, &mut events)
            .await?;
        if let Some(phase) = phase {
            self.round = Some(Progress {
                phase,
                revision: round.revision(),
                ..progress
            });
        }
        Ok((events, false))
    }

    async fn advance_round(
        &self,
        db: &mut PgConnection,
        round: &mut Record,
        run: RoundRun<'_>,
        phase: Phase,
        events: &mut Vec<EventDraft>,
    ) -> Result<Option<Phase>, Fault> {
        let phase = match phase {
            Phase::Named { after } => self.named_phase(db, round, run, &after, events).await?,
            Phase::Draft { after, pending } => {
                self.draft_phase(
                    db,
                    round,
                    run,
                    DraftPage {
                        after: &after,
                        pending,
                    },
                    events,
                )
                .await?
            }
            Phase::Manifest { ordinal, pending } => {
                self.scan_manifest(db, round, run, ManifestPage { ordinal, pending }, events)
                    .await?
            }
            Phase::CloseManifest { ordinal } => {
                self.close_manifest(db, round, run, ordinal, events).await?
            }
            Phase::Recipients { .. } => return Err(Error::Conflict.into()),
        };
        Ok(phase)
    }

    async fn next_round(
        &mut self,
        db: &mut PgConnection,
        project: &str,
        cutoff: OffsetDateTime,
    ) -> Result<bool, Fault> {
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
            return Ok(true);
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
        Ok(false)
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
        let live = sqlx::query_scalar::<_, Option<Value>>(include_str!("../warning_dispatch.sql"))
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
        let legacy = warning_dispatch::legacy_warnings(round)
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
                DECISION,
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
