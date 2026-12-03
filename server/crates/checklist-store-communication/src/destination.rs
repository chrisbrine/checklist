use checklist_domain::{communication::Audience, identity::Digest};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use checklist_store_routing::routing;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub async fn owner_note_destination(
    db: &mut PgConnection,
    project: &str,
    subject: &str,
    ticket: bool,
) -> Result<Value, Fault> {
    let writable = writable(db, project, subject, ticket).await?;
    let route = if writable {
        routing::handlers(
            db,
            project,
            ticket.then_some(subject),
            (!ticket).then_some(subject),
            Audience::All,
            None,
        )
        .await?
    } else {
        routing::Route::default()
    };
    let recipients: Vec<_> = route
        .targets
        .values()
        .map(|target| {
            json!({
                "session_id":target.session, "display":target.display,
                "authorization_generation":target.generation.to_string(), "role":target.role,
            })
        })
        .collect();
    let fences: Vec<_> = route
        .targets
        .values()
        .map(|target| {
            (
                &target.attempt,
                &target.triage,
                &target.orchestration,
                target.grant,
            )
        })
        .collect();
    let token = Digest::canonical(&(
        project,
        subject,
        ticket,
        writable,
        &recipients,
        fences,
        route.stale,
    ))
    .map_err(Error::from)?;
    let mut destination = json!({"project_id":project,"writable":writable,
        "token":token,"recipients":recipients});
    destination[if ticket { "task_id" } else { "triage_id" }] = json!(subject);
    Ok(destination)
}

async fn writable(
    db: &mut PgConnection,
    project: &str,
    subject: &str,
    ticket: bool,
) -> Result<bool, Fault> {
    let writable: bool = if ticket {
        sqlx::query_scalar(
            "SELECT NOT (p.archived OR t.archived OR t.trashed OR t.purged)
             FROM checklist.projects p JOIN checklist.tickets t ON t.project_id=p.id
             WHERE p.id=$1 AND t.id=$2",
        )
        .bind(project)
        .bind(subject)
        .fetch_one(&mut *db)
        .await?
    } else {
        sqlx::query_scalar(
            "SELECT NOT (p.archived OR t.archived)
             FROM checklist.projects p JOIN checklist.triages t ON t.project_id=p.id
             WHERE p.id=$1 AND t.id=$2",
        )
        .bind(project)
        .bind(subject)
        .fetch_one(&mut *db)
        .await?
    };
    Ok(writable)
}
