use crate::base::limits::{MIB, PART_BYTES};
use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, header},
    response::Response,
};
use checklist_store_activity_service::activity::{CursorKey, HistoryQuery};
use checklist_store_projects::ReadError;
use checklist_store_runtime::{Store, activity::AuthorizeActivity};
use futures_util::stream;
use serde_json::json;
use std::{convert::Infallible, io};
use tokio::sync::OwnedSemaphorePermit;

// Hold shared arena capacity for the current database row, its decode and the
// bounded set of message references. Output pages take their own permits.
const ROW_WORK_BYTES: usize = 2 * MIB;

/// Reserve against the server's shared transient arena without waiting. The
/// snapshot commits before the body is published, so a slow client holds only
/// charged output pages, and each permit follows its bytes through transport.
pub async fn history_response(
    store: &Store,
    auth: &impl AuthorizeActivity,
    key: &CursorKey,
    query: HistoryQuery<'_>,
    mut reserve: impl FnMut(usize) -> Option<OwnedSemaphorePermit> + Send,
) -> Result<Response, ReadError> {
    let working =
        reserve(ROW_WORK_BYTES).ok_or_else(|| ReadError::Rule("PROJECTION_BUSY", json!({})))?;
    let mut output = HistoryOutput {
        reserve,
        pages: Vec::new(),
    };
    store
        .activity_history(auth, key, query, &mut output)
        .await?;
    drop(working);
    let body = stream::iter(
        output
            .pages
            .into_iter()
            .map(|page| Ok::<_, Infallible>(Bytes::from_owner(page))),
    );
    let mut response = Response::new(Body::from_stream(body));
    response
        .extensions_mut()
        .insert(crate::base::BoundedRawOutput);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

struct HistoryPage {
    bytes: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for HistoryPage {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

struct HistoryOutput<F> {
    reserve: F,
    pages: Vec<HistoryPage>,
}

impl<F: FnMut(usize) -> Option<OwnedSemaphorePermit>> io::Write for HistoryOutput<F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self
            .pages
            .last()
            .is_none_or(|page| page.bytes.len() == PART_BYTES)
        {
            let permit = (self.reserve)(PART_BYTES).ok_or(io::ErrorKind::WouldBlock)?;
            let mut page = Vec::new();
            page.try_reserve_exact(PART_BYTES)
                .map_err(|_| io::ErrorKind::WouldBlock)?;
            self.pages.push(HistoryPage {
                bytes: page,
                _permit: permit,
            });
        }
        let page = self.pages.last_mut().expect("output page reserved");
        let written = bytes.len().min(PART_BYTES - page.bytes.len());
        page.bytes.extend_from_slice(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
