//! Compatibility entry points for activity services.
use crate::Store;
use crate::identity::Subject;
use checklist_domain::identity::Digest;
use checklist_store_activity_service::activity as service;
pub use checklist_store_activity_service::activity::{
    ActivityRequest, Cursor, CursorKey, EventPage, HealthAnswer, HealthFacts, HealthLookup,
    HealthTarget, HistoryQuery, HistorySubject, Progress, Start, validate_settings,
};
use checklist_store_admission::TransactionWork;
use checklist_store_core::{Error, Identity};
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;
use std::io::Write;
use time::OffsetDateTime;
impl Store {
    pub async fn activity_bootstrap<T, F>(
        &self,
        auth: &impl AuthorizeActivity,
        key: &CursorKey,
        projection: F,
    ) -> Result<(String, T), Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection, &'db Coverage) -> Result<T, Error>,
    {
        let (mut bootstrap, coverage) =
            service::prepare_activity_bootstrap(&self.primary, &Authority(auth), key).await?;
        let result = projection(bootstrap.connection(), &Coverage(coverage)).await?;
        Ok((bootstrap.finish().await?, result))
    }
    pub async fn activity_events(
        &self,
        auth: &impl AuthorizeActivity,
        key: &CursorKey,
        start: Start<'_>,
    ) -> Result<EventPage, Error> {
        service::activity_events(&self.primary, &Authority(auth), key, start).await
    }
    pub async fn check_activity_output(
        &self,
        auth: &impl AuthorizeActivity,
        key: &CursorKey,
        token: &str,
    ) -> Result<(), Error> {
        service::check_activity_output(&self.primary, &Authority(auth), key, token).await
    }
    pub async fn check_activity_transport(
        &self,
        auth: &impl AuthorizeActivity,
        expected: Digest,
    ) -> Result<(), Error> {
        service::check_activity_transport(&self.primary, &Authority(auth), expected).await
    }
    pub async fn activity_history(
        &self,
        auth: &impl AuthorizeActivity,
        key: &CursorKey,
        query: HistoryQuery<'_>,
        output: &mut (impl Write + Send),
    ) -> Result<(), ReadError> {
        service::activity_history(&self.primary, &Authority(auth), key, query, output).await
    }
    pub async fn activity_changes(
        &self,
        auth: &impl AuthorizeActivity,
        key: &CursorKey,
        query: service::ChangesQuery<'_>,
    ) -> Result<Value, ReadError> {
        service::activity_changes(&self.primary, &Authority(auth), key, query).await
    }
    pub async fn activity_changes_anchored(
        &self,
        auth: &impl AuthorizeActivity,
        key: &CursorKey,
        query: service::ChangesReadQuery<'_>,
    ) -> Result<Value, ReadError> {
        service::activity_changes_anchored(&self.primary, &Authority(auth), key, query).await
    }
    /// One check that sends its notes.
    pub async fn observe_activity_health(
        &self,
        lookup: &impl HealthLookup,
        project: &str,
        task: &str,
        observed_at: OffsetDateTime,
    ) -> Result<bool, ReadError> {
        let notes = service::HealthNotes::Sent;
        service::observe_activity_health(&self.primary, lookup, project, task, observed_at, notes)
            .await
    }
}

pub trait AuthorizeActivity: Send + Sync {
    fn authorize(
        &self,
        db: &mut PgConnection,
        request: ActivityRequest<'_>,
    ) -> impl Future<Output = Result<Coverage, Error>> + Send;
}
impl<T: service::AuthorizeActivity> AuthorizeActivity for T {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        request: ActivityRequest<'_>,
    ) -> Result<Coverage, Error> {
        service::AuthorizeActivity::authorize(self, db, request)
            .await
            .map(Coverage)
    }
}

pub struct Coverage(service::Coverage);
impl Coverage {
    pub fn new(
        subject: Subject,
        projects: Vec<(String, i64)>,
        designation: Option<(uuid::Uuid, i64, i64)>,
    ) -> Result<Self, Error> {
        service::Coverage::new(snapshot(&subject), projects, designation).map(Self)
    }
    pub(crate) fn project_ids(&self) -> Vec<&str> {
        self.0.project_ids()
    }
    pub(crate) fn binding(&self, identity: Identity) -> Value {
        self.0.binding(identity)
    }
}
pub(crate) struct Authority<'a, A>(pub(crate) &'a A);
impl<A: AuthorizeActivity> service::AuthorizeActivity for Authority<'_, A> {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        request: ActivityRequest<'_>,
    ) -> Result<service::Coverage, Error> {
        self.0
            .authorize(db, request)
            .await
            .map(|coverage| coverage.0)
    }
}
fn snapshot(subject: &Subject) -> service::ActivitySubject {
    service::ActivitySubject {
        audience: subject.audience(),
        id: subject.issuer_id().to_owned(),
        principal: subject.principal().to_owned(),
        generation: subject.generation(),
        epoch: subject.authority_epoch(),
    }
}
pub async fn health_get(
    store: &Store,
    auth: &impl AuthorizeActivity,
    lookup: &impl HealthLookup,
    project: &str,
    task: &str,
) -> Result<checklist_store_projects::ResourceView, ReadError> {
    service::health_get(&store.primary, &Authority(auth), lookup, project, task).await
}
pub async fn health_respond(
    db: &mut PgConnection,
    lookup: &impl HealthLookup,
    subject: &Subject,
    project: &str,
    task: &str,
    answer: &HealthAnswer,
) -> Result<TransactionWork<Value>, ReadError> {
    service::health_respond(db, lookup, &snapshot(subject), project, task, answer).await
}
pub async fn reconcile_health_reply(
    db: &mut PgConnection,
    lookup: &impl HealthLookup,
    subject: &Subject,
    project: &str,
    task: &str,
    reply: &str,
) -> Result<Option<TransactionWork<Value>>, ReadError> {
    service::reconcile_health_reply(db, lookup, &snapshot(subject), project, task, reply).await
}
