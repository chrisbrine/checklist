mod cursor;
mod inventory;

pub use inventory::{INVENTORY_SQL, InventoryPage, Seek};

use super::{Error, Objects, Requirement, Status};
use crate::versions::{Authority, Issuer};
use futures_util::StreamExt;
use serde_json::Value;
use std::{future::Future, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};

/// One authorized census window, shared by the original and storage routes.
pub struct Census<'a> {
    project: &'a str,
    scope: cursor::Scope,
    key: Option<&'a [u8; 32]>,
    limit: usize,
    start: Seek,
}

impl<'a> Census<'a> {
    pub fn new(
        project: &'a str,
        (authority, issuer): (&Authority, &Issuer<'_>),
        (limit, include_global, after): (usize, bool, Option<&str>),
        key: Option<&'a [u8; 32]>,
    ) -> Result<Self, Error> {
        if include_global && !issuer.owner {
            return Err(Error::Forbidden);
        }
        let scope = cursor::Scope::new(project, authority, issuer.id, limit, include_global);
        let start = match key {
            Some(key) => cursor::read(&scope, key, after)?.unwrap_or_default(),
            None => Seek {
                id: after.unwrap_or_default().into(),
                ..Seek::default()
            },
        };
        Ok(Self {
            project,
            scope,
            key,
            limit,
            start,
        })
    }

    pub fn start(&self) -> Seek {
        self.start.clone()
    }

    /// This phase owns only copied descriptors. A slow object store holds no SQL connection.
    pub async fn inspect(
        self,
        inventory: InventoryPage,
        objects: &Objects,
    ) -> Result<(Vec<Value>, Option<String>, usize), Error> {
        let until = Instant::now() + Duration::from_millis(3200);
        let mut issues = Vec::new();
        let mut last = self.start.clone();
        let candidates = inventory.rows.len();
        let mut examined = 0;
        let census = &self;
        let rows = futures_util::stream::iter(inventory.rows)
            .map(|(seek, row)| async move { (seek, census.inspect_row(objects, row).await) })
            .buffered(8);
        futures_util::pin_mut!(rows);
        while issues.len() < self.limit
            && let Ok(Some((seek, entry))) = timeout_at(until, rows.next()).await
        {
            examined += 1;
            last = seek;
            issues.extend(entry);
        }
        let next = if examined == candidates && !inventory.more {
            None
        } else {
            Some(match self.key {
                Some(key) => cursor::write(&self.scope, key, last)?,
                None => last.id,
            })
        };
        Ok((issues, next, examined))
    }

    async fn inspect_row(&self, objects: &Objects, row: Option<Requirement>) -> Option<Value> {
        let row = row?;
        let status = timeout(
            Duration::from_millis(1500),
            row.status(objects, self.project),
        )
        .await
        .unwrap_or(Status::Uncheckable);
        let state = match status {
            Status::Present => return None,
            Status::Absent if row.settled() => "settled",
            Status::Absent => "unsettled",
            Status::Uncheckable => "uncheckable",
        };
        Some(row.view(self.project, state))
    }
}

static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub async fn run_census<T, E: From<Error>>(
    request: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let _slot = SLOTS
        .try_acquire()
        .map_err(|_| Error::Rule("OBJECT_WORK_BUSY"))?;
    census_within(8, request).await
}

pub async fn census_within<T, E: From<Error>>(
    seconds: u64,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    timeout(Duration::from_secs(seconds), work)
        .await
        .map_err(|_| Error::Rule("OBJECT_WORK_BUSY"))?
}

#[cfg(test)]
mod tests;
