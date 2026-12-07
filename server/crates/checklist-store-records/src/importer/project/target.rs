use super::preflight::Source;
use crate::importer::{Error, Result};
use checklist_move_json::replay::ReplayItems;
use serde_json::Value;
use sqlx::{
    Execute, FromRow, PgConnection, Postgres,
    postgres::{PgArguments, PgRow},
    query::{Query, QueryScalar},
};

pub(super) enum Target<'a> {
    Live(&'a mut PgConnection),
    Dry(&'a Source<'a>, Option<ReplayItems>),
}

impl Target<'_> {
    pub(super) fn live(&mut self) -> Option<&mut PgConnection> {
        match self {
            Self::Live(db) => Some(db),
            Self::Dry(..) => None,
        }
    }

    pub(super) fn source(&self) -> Option<&Source<'_>> {
        match self {
            Self::Dry(source, _) => Some(source),
            Self::Live(_) => None,
        }
    }

    pub(super) fn capture_replay(&mut self) {
        if let Self::Dry(_, replay) = self {
            *replay = Some(ReplayItems::default());
        }
    }

    pub(super) fn save_item(&mut self, section: &str, value: &Value) -> Result<()> {
        let Self::Dry(_, Some(replay)) = self else {
            return Ok(());
        };
        replay.push(section, value).map_err(Error::Unproved)
    }
}

pub(super) trait WriteQuery {
    async fn write(self, target: &mut Target<'_>) -> Result<u64>;
    async fn returning(self, target: &mut Target<'_>) -> Result<bool>;
}

impl WriteQuery for Query<'_, Postgres, PgArguments> {
    async fn write(self, target: &mut Target<'_>) -> Result<u64> {
        if let Some(db) = target.live() {
            return Ok(self.execute(db).await?.rows_affected());
        }
        encode(self)?;
        Ok(1)
    }

    async fn returning(self, target: &mut Target<'_>) -> Result<bool> {
        if let Some(db) = target.live() {
            return Ok(self.fetch_optional(db).await?.is_some());
        }
        encode(self)?;
        Ok(true)
    }
}

pub(super) trait ReadScalar<T> {
    async fn read(self, target: &mut Target<'_>) -> Result<Option<T>>;
    async fn read_all(self, target: &mut Target<'_>) -> Result<Vec<T>>;
    async fn read_one(self, target: &mut Target<'_>, dry_value: T) -> Result<T>;
}

impl<T: Send + Unpin> ReadScalar<T> for QueryScalar<'_, Postgres, T, PgArguments>
where
    (T,): for<'r> FromRow<'r, PgRow>,
{
    async fn read(self, target: &mut Target<'_>) -> Result<Option<T>> {
        if let Some(db) = target.live() {
            return Ok(self.fetch_optional(db).await?);
        }
        encode(self)?;
        Ok(None)
    }

    async fn read_all(self, target: &mut Target<'_>) -> Result<Vec<T>> {
        if let Some(db) = target.live() {
            return Ok(self.fetch_all(db).await?);
        }
        encode(self)?;
        Ok(Vec::new())
    }

    async fn read_one(self, target: &mut Target<'_>, dry_value: T) -> Result<T> {
        if let Some(db) = target.live() {
            return Ok(self.fetch_one(db).await?);
        }
        encode(self)?;
        Ok(dry_value)
    }
}

pub(super) fn encode<'q>(mut query: impl Execute<'q, Postgres>) -> Result<()> {
    query
        .take_arguments()
        .map_err(|_| Error::Invalid("move SQL argument encoding"))?;
    Ok(())
}
