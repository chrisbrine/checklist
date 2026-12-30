use super::*;
pub(super) use checklist_domain::communication::inbox_projection::InboxView;
use checklist_domain::communication::inbox_query::InboxQuery as WireInboxQuery;
use std::ops::Deref;

#[derive(Clone, Debug)]
pub struct InboxQuery<'a>(WireInboxQuery<'a>);

impl<'a> InboxQuery<'a> {
    /// Any page, filter, view, or exact-pointer selector enables a scoped inbox read.
    pub fn from_args(args: &'a Value) -> Result<Option<Self>, ReadError> {
        WireInboxQuery::parse(args)
            .map(|q| q.map(Self))
            .map_err(|(code, details)| ReadError::Rule(code, details))
    }
}

impl<'a> Deref for InboxQuery<'a> {
    type Target = WireInboxQuery<'a>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub struct InboxPageInput<'a> {
    pub query: InboxQuery<'a>,
    pub project: Option<&'a str>,
    pub key: &'a [u8],
}

pub(super) struct Page<'a> {
    pub(super) after: i64,
    pub(super) attempt: Option<&'a str>,
    pub(super) limit: usize,
    binding: String,
    now: i64,
    key: &'a [u8],
}

impl<'a> Page<'a> {
    pub(super) async fn open(
        db: &mut PgConnection,
        caller: &Subject,
        projects: &[String],
        designation: Option<(Uuid, i64)>,
        input: InboxPageInput<'a>,
    ) -> Result<Self, ReadError> {
        let InboxPageInput {
            query,
            key,
            project,
        } = input;
        let limit = match query.limit {
            None | Some(0) => 50,
            Some(limit) => limit.min(200) as usize,
        };
        let (incarnation, now): (Uuid, i64) = sqlx::query_as(
            "SELECT incarnation,EXTRACT(EPOCH FROM statement_timestamp())::bigint
               FROM checklist.installation",
        )
        .fetch_one(&mut *db)
        .await?;
        let grants: Vec<(String, i64)> = sqlx::query_as(
            "SELECT project_id::text,generation::bigint FROM checklist.project_grants
               WHERE issuer_id=$1 AND revoked_at IS NULL AND project_id::text=ANY($2)
               ORDER BY project_id",
        )
        .bind(caller.id.as_str())
        .bind(projects)
        .fetch_all(db)
        .await?;
        let binding = Digest::canonical(&(
            "session_inbox",
            incarnation,
            &caller.id,
            caller.epoch,
            caller.generation,
            project,
            query.attempt,
            projects,
            grants,
            designation,
        ))
        .map_err(Error::from)?
        .to_string();
        let after = query
            .cursor
            .map(|cursor| checklist_store_core::cursors::open_page(cursor, &binding, now, key))
            .transpose()?
            .unwrap_or(0);
        Ok(Self {
            after,
            attempt: query.attempt,
            limit,
            binding,
            now,
            key,
        })
    }

    pub(super) fn next(&self) -> Result<String, Error> {
        checklist_store_core::cursors::seal_page(self.after, &self.binding, self.now, self.key)
    }
}
