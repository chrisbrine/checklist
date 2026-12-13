use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, Fault};
use serde_json::Value;
use sqlx::PgConnection;

/// A terminal write invokes the assembled effects on the same transaction.
pub type TerminalTransition =
    for<'db> fn(
        &'db mut PgConnection,
        &'db str,
        &'db str,
        &'db Actor,
        &'db mut Vec<EventDraft>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), Fault>> + Send + 'db>>;

pub struct TriageMembershipChange<'a> {
    pub triage: &'a str,
    pub action: &'a str,
    pub restore: Option<TriageRestore>,
}

pub enum TriageRestore {
    Open,
    AutoArchived(i64),
    AlreadyArchived,
}

pub type ChangeTriageMembership =
    for<'db> fn(
        &'db mut PgConnection,
        &'db str,
        &'db Value,
        TriageMembershipChange<'db>,
        &'db Actor,
        &'db mut Vec<EventDraft>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), Fault>> + Send + 'db>>;

pub struct Effects<'a> {
    pub actor: &'a Actor,
    pub events: &'a mut Vec<EventDraft>,
    pub terminal: TerminalTransition,
    pub triage_membership: ChangeTriageMembership,
}

impl Effects<'_> {
    pub(super) async fn finish(
        &mut self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
    ) -> Result<(), Fault> {
        (self.terminal)(db, project, task, self.actor, self.events).await
    }
}
