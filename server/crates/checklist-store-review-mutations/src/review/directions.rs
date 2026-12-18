use super::{DirectionProof, Result, Review, actor, attempts};
use checklist_store_authority::{
    Subject,
    directions::{self, DirectionScope},
};
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;

impl Review<'_> {
    pub(super) fn direction_scope(&self) -> DirectionScope<'_> {
        DirectionScope {
            project: self.project,
            task: self.task,
            actor: &self.actor,
            ticket: &self.ticket,
            settings: &self.settings,
        }
    }
}

/// Mint on the same read snapshot as the authenticated task/review context.
/// The caller must admit project read scope before giving its subject to this
/// routine. Do not mint a replacement inside a write.
pub async fn mint_direction_cursor(
    store: &DirectionProof<'_>,
    db: &mut PgConnection,
    p: &str,
    task: &str,
    subject: &Subject<'_>,
) -> std::result::Result<String, ReadError> {
    let (cursor, _) = mint_cursor_and_settings(store, db, p, task, subject).await?;
    Ok(cursor)
}

/// [`mint_direction_cursor`] that also returns the project row it read, so a worker
/// `task_context` reads that row once (CL-739).
pub async fn mint_cursor_and_settings(
    store: &DirectionProof<'_>,
    db: &mut PgConnection,
    p: &str,
    task: &str,
    subject: &Subject<'_>,
) -> std::result::Result<(String, Value), ReadError> {
    let work = Review::load(db, p, task, actor(subject)).await?;
    attempts::validate_actor(db, &work).await?;
    let cursor = directions::mint(store, db, &work.direction_scope()).await?;
    Ok((cursor, work.settings))
}

pub async fn owner_direction_cursor(
    store: &DirectionProof<'_>,
    db: &mut PgConnection,
    p: &str,
    task: &str,
    principal: &str,
) -> std::result::Result<String, ReadError> {
    let work = Review::load(
        db,
        p,
        task,
        checklist_store_projects::Actor {
            principal: principal.into(),
            issuer: String::new(),
            generation: 0,
            key_version: 0,
            proof: None,
            command_id: String::new(),
        },
    )
    .await?;
    Ok(directions::mint(store, db, &work.direction_scope()).await?)
}

pub(super) async fn require_addressed(db: &mut PgConnection, work: &Review<'_>) -> Result<()> {
    directions::require_addressed(db, &work.direction_scope()).await
}

pub(super) async fn validate(db: &mut PgConnection, work: &Review<'_>, args: &Value) -> Result<()> {
    directions::validate(work.store.as_ref(), db, &work.direction_scope(), args).await
}
