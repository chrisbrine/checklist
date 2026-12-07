//! Release exact enrolled claims under the shared source and descendant fences.
use super::{Actor, EventDraft, Fault, Result, StoreGeneration, Work, attempts, claims, tickets};
use crate::projects::project;
use checklist_store_core::Error;
use serde_json::json;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
pub(super) struct SessionBinding<'a> {
    pub session: &'a str,
    pub generation: i64,
    pub installation: &'a str,
    pub domain: &'a str,
}

pub(super) enum Cause {
    NativeClosure,
    OwnerDisconnect,
}
impl Cause {
    fn blocker_key(&self) -> &'static str {
        match self {
            Self::NativeClosure => "native_closure_blocker",
            Self::OwnerDisconnect => "owner_disconnect_blocker",
        }
    }
    fn pending_event(&self) -> &'static str {
        match self {
            Self::NativeClosure => "native_closure_release_pending",
            Self::OwnerDisconnect => "owner_disconnect_release_pending",
        }
    }
    fn released_event(&self) -> &'static str {
        match self {
            Self::NativeClosure => "work_released_native_closure",
            Self::OwnerDisconnect => "work_released_owner_disconnect",
        }
    }
}

pub(super) struct Release<'a> {
    pub target: SessionBinding<'a>,
    pub reason: Cause,
    pub reference: &'a str,
    pub actor: &'a Actor,
    pub store: StoreGeneration,
}
#[derive(Default)]
pub(in crate::work) struct Outcome {
    pub released: Vec<String>,
    pub pending: Vec<String>,
    pub events: Vec<EventDraft>,
}
impl Release<'_> {
    pub(super) async fn run(&self, db: &mut PgConnection, p: &str) -> Result<Outcome> {
        let matched = self.matched(db, p).await?;
        let mut outcome = Outcome::default();
        let mut remaining: BTreeSet<String> = matched.keys().cloned().collect();
        while !remaining.is_empty() {
            self.release_layer(db, p, &matched, &mut remaining, &mut outcome)
                .await?;
        }
        Ok(outcome)
    }

    async fn release_layer(
        &self,
        db: &mut PgConnection,
        p: &str,
        matched: &BTreeMap<String, attempts::Attempt>,
        remaining: &mut BTreeSet<String>,
        outcome: &mut Outcome,
    ) -> Result<()> {
        for id in leaves(remaining, matched)? {
            remaining.remove(&id);
            self.release_leaf(db, p, &id, &matched[&id], outcome)
                .await?;
        }
        Ok(())
    }

    async fn matched(
        &self,
        db: &mut PgConnection,
        p: &str,
    ) -> Result<BTreeMap<String, attempts::Attempt>> {
        let binding = self.target;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id::text FROM checklist.attempts WHERE project_id=$1 AND session_id=$2
              AND authorization_generation=$3 AND state='active' AND details->>'installation'=$4
              AND details->>'execution_domain'=$5 ORDER BY id",
        )
        .bind(p)
        .bind(binding.session)
        .bind(binding.generation)
        .bind(binding.installation)
        .bind(binding.domain)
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
        let detail = match self.reason {
            Cause::NativeClosure => {
                json!({"native_closure_pending":reference,"native_closure_blocker":blocker})
            }
            Cause::OwnerDisconnect => {
                json!({"owner_disconnect_pending":reference,"owner_disconnect_blocker":blocker})
            }
        };
        let changed = sqlx::query_as::<_, (i64,)>(include_str!("session_release_pending.sql"))
            .bind(p)
            .bind(id)
            .bind(detail)
            .bind(self.reason.blocker_key())
            .bind(blocker)
            .fetch_optional(&mut *db)
            .await?;
        if let Some((revision,)) = changed {
            events.push(actor.event(
                p,
                (&attempt.task, "task"),
                self.reason.pending_event(),
                revision,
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
        let details = match self.reason {
            Cause::NativeClosure => {
                json!({"native_closure_ref":reference,"native_closure_pending":null,"native_closure_blocker":null,
                "reason":"Verified native closure."})
            }
            Cause::OwnerDisconnect => {
                json!({"owner_disconnect_ref":reference,"owner_disconnect_pending":null,"owner_disconnect_blocker":null,
                "reason":"The owner disconnected this conversation."})
            }
        };
        claims::finish_for_pickup(db, &mut work, attempt, "released", "queued", &details).await?;
        let mut events = work.events;
        events.push(actor.event(
            p,
            (&attempt.task, "task"),
            self.reason.released_event(),
            work.ticket["revision"].as_i64().ok_or(Error::Conflict)?,
            json!({"attempt_id":id,"observation_ref":reference}),
        ));

        Ok(events)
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
