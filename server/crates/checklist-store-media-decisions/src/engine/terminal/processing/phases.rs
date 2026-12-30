use super::{
    EventDraft, Fault, PAGE_SIZE, Phase, Record, TerminalMediaNotes, Trigger, all_done, array, get,
    media, named_page, pending_members, system_actor, warning_dispatch,
};
use crate::engine::rework;
use serde_json::json;
use sqlx::PgConnection;
use time::OffsetDateTime;

#[derive(Clone, Copy)]
pub(super) struct RoundRun<'a> {
    pub(super) project: &'a str,
    pub(super) round: &'a str,
    pub(super) cutoff: OffsetDateTime,
    pub(super) trigger: &'a str,
}

pub(super) struct RecipientPage<'a> {
    pub(super) after: &'a str,
    pub(super) body: &'a str,
}

pub(super) struct RecipientOutcome {
    pub(super) events: Vec<EventDraft>,
    pub(super) last: Option<String>,
}

pub(super) struct DraftPage<'a> {
    pub(super) after: &'a str,
    pub(super) pending: i64,
}

pub(super) struct ManifestPage {
    pub(super) ordinal: u64,
    pub(super) pending: i64,
}

impl Trigger {
    pub(super) async fn notify_page(
        &self,
        db: &mut PgConnection,
        round: Option<&Record>,
        run: RoundRun<'_>,
        notes: &impl TerminalMediaNotes,
        page: RecipientPage<'_>,
    ) -> Result<RecipientOutcome, Fault> {
        let RecipientPage { after, body } = page;
        let mut events = Vec::new();
        let recipients = named_page(db, run.project, run.round, run.cutoff, after).await?;
        for task in &recipients {
            self.notify_recipient(db, (round, run), notes, (task, body), &mut events)
                .await?;
        }
        Ok(RecipientOutcome {
            events,
            last: recipients.into_iter().next_back(),
        })
    }

    async fn notify_recipient(
        &self,
        db: &mut PgConnection,
        (round, run): (Option<&Record>, RoundRun<'_>),
        notes: &impl TerminalMediaNotes,
        (task, body): (&str, &str),
        events: &mut Vec<EventDraft>,
    ) -> Result<(), Fault> {
        if self.reason.is_none() && round.is_some_and(|round| legacy_warning_sent(round, task)) {
            return Ok(());
        }
        let fence = self
            .recipient_fence(db, run.project, round, task, run.cutoff)
            .await?;
        warning_dispatch::dispatch_recipient(
            db,
            notes,
            warning_dispatch::Warning {
                project: run.project,
                round: run.round,
                task,
                trigger: self.reason.as_ref().map(|_| self.task.as_str()),
                body,
                fence: fence.as_ref(),
            },
            events,
        )
        .await
    }

    pub(super) async fn named_phase(
        &self,
        db: &mut PgConnection,
        round: &mut Record,
        run: RoundRun<'_>,
        after: &str,
        events: &mut Vec<EventDraft>,
    ) -> Result<Option<Phase>, Fault> {
        let state = round.body["state"].as_str().map(str::to_owned);
        if let Some(reason) = &self.reason {
            return Ok(self.warning_phase_for_reason(round, state.as_deref(), reason, events));
        }
        let named = named_page(db, run.project, run.round, run.cutoff, after).await?;
        if !all_done(db, run.project, &named, run.cutoff).await? {
            return Ok(None);
        }
        if let Some(last) = named.last() {
            return Ok(Some(Phase::Named {
                after: last.clone(),
            }));
        }
        if state.as_deref() == Some("open") {
            return Ok(Some(Phase::Manifest {
                ordinal: 0,
                pending: 0,
            }));
        }
        if state.as_deref() == Some("draft") {
            return Ok(Some(Phase::Draft {
                after: String::new(),
                pending: 0,
            }));
        }
        self.archive(db, round, events).await?;
        Ok(None)
    }

    fn warning_phase_for_reason(
        &self,
        round: &mut Record,
        state: Option<&str>,
        reason: &str,
        events: &mut Vec<EventDraft>,
    ) -> Option<Phase> {
        if !matches!(state, Some("draft" | "open"))
            || array(&round.body["terminal_task_warnings"])
                .iter()
                .any(|warning| warning["task_id"] == self.task)
        {
            return None;
        }
        let title = round.body["title"].as_str().unwrap_or("Media round");
        Some(self.warning(
            round,
            events,
            format!(
                "{title} stays open because linked ticket {} is {reason}; change its ticket links or cancel and archive the round.",
                self.key
            ),
        ))
    }

    pub(super) async fn draft_phase(
        &self,
        db: &mut PgConnection,
        round: &mut Record,
        run: RoundRun<'_>,
        page: DraftPage<'_>,
        events: &mut Vec<EventDraft>,
    ) -> Result<Option<Phase>, Fault> {
        let DraftPage { after, pending } = page;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT id::text FROM checklist.media_records
                     WHERE project_id=$1 AND round_id=$2 AND family='media_item' AND id>$3
                     ORDER BY id LIMIT $4",
        )
        .bind(run.project)
        .bind(run.round)
        .bind(after)
        .bind(PAGE_SIZE)
        .fetch_all(&mut *db)
        .await?;
        let phase = if let Some(last) = rows.last() {
            Some(Phase::Draft {
                after: last.clone(),
                pending: pending + rows.len() as i64,
            })
        } else if pending > 0 {
            Some(self.pending_warning(round, events, pending))
        } else {
            round.body["cancellation_reason"] = json!(format!(
                "Linked task {} is Done; empty Draft has no published manifest.",
                self.task
            ));
            round.body["canceled_by"] = system_actor(&self.task);
            self.archive(db, round, events).await?;
            None
        };
        Ok(phase)
    }

    pub(super) async fn scan_manifest(
        &self,
        db: &mut PgConnection,
        round: &Record,
        run: RoundRun<'_>,
        page: ManifestPage,
        events: &mut Vec<EventDraft>,
    ) -> Result<Option<Phase>, Fault> {
        let ManifestPage {
            ordinal,
            mut pending,
        } = page;
        let manifest = get(db, run.project, media::MANIFEST, &round.body["manifest_id"]).await?;
        let phase = if let Some(members) =
            media::manifest::manifest_member_page(db, &manifest, ordinal).await?
        {
            pending += pending_members(db, round, members).await?;
            Some(Phase::Manifest {
                ordinal: ordinal + 1,
                pending,
            })
        } else if pending > 0 {
            Some(self.pending_warning(round, events, pending))
        } else {
            Some(Phase::CloseManifest { ordinal: 0 })
        };
        Ok(phase)
    }

    pub(super) async fn close_manifest(
        &self,
        db: &mut PgConnection,
        round: &mut Record,
        run: RoundRun<'_>,
        ordinal: u64,
        events: &mut Vec<EventDraft>,
    ) -> Result<Option<Phase>, Fault> {
        let manifest = get(db, run.project, media::MANIFEST, &round.body["manifest_id"]).await?;
        let actor = system_actor(&self.task);
        let Some(members) = media::manifest::manifest_member_page(db, &manifest, ordinal).await?
        else {
            rework::terminal_finish(db, round, &manifest, &actor, run.trigger).await?;
            self.archive(db, round, events).await?;
            return Ok(None);
        };
        let references = array(&round.body["record_references"]).len();
        rework::terminal_finish_page(
            db,
            round,
            &manifest,
            members,
            rework::TerminalPage {
                trigger: run.trigger,
                ordinal,
                task: &self.task,
                actor: &actor,
            },
        )
        .await?;
        if array(&round.body["record_references"]).len() != references {
            media::replace_head(db, round).await?;
        }
        Ok(Some(Phase::CloseManifest {
            ordinal: ordinal + 1,
        }))
    }
}

fn legacy_warning_sent(round: &Record, task: &str) -> bool {
    warning_dispatch::legacy_warnings(round)
        .iter()
        .any(|warning| warning["task_id"] == task && warning["stage"] == "all_named_done")
}
