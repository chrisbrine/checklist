//! Scoped Needs You reads, inside the caller's authenticated snapshot.
use checklist_domain::{
    identity::Digest,
    protocol::{ReadKind, ReadQuery, dto::*},
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

mod answers;
mod detail;
mod files;
mod forms;
mod list;

pub struct Access<'a> {
    pub owner: bool,
    pub tickets: Vec<&'a str>,
    pub files: Vec<&'a str>,
    pub agents: Vec<&'a str>,
}

pub struct Request<'a> {
    project: &'a str,
    id: &'a str,
    owner: bool,
    tickets: bool,
    files: bool,
    agents: bool,
}

pub struct Section {
    pub rows: Vec<Value>,
    pub meta: Value,
}

impl Access<'_> {
    pub fn request<'a>(&self, project: &'a str, id: &'a str) -> Request<'a> {
        Request {
            project,
            id,
            owner: self.owner,
            tickets: self.tickets.contains(&project),
            files: self.files.contains(&project),
            agents: self.agents.contains(&project),
        }
    }
}

impl Request<'_> {
    pub async fn page(
        &self,
        db: &mut PgConnection,
        kind: ReadKind,
        query: &ReadQuery,
        offset: i64,
        limit: usize,
    ) -> Result<Section, Error> {
        match kind {
            ReadKind::RequestAnswers => self.history(db, offset, limit, false).await,
            ReadKind::RequestRecipients => {
                self.recipients(
                    db,
                    query.get("answer").ok_or(Error::InvalidInput)?,
                    offset,
                    limit,
                )
                .await
            }
            ReadKind::RequestFiles => {
                self.files_page(
                    db,
                    query.get("kind").ok_or(Error::InvalidInput)?,
                    offset,
                    limit,
                )
                .await
            }
            _ => Err(Error::InvalidInput),
        }
    }
}
