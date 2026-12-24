//! Scoped AEAD continuation cursors for bounded `my_work` sections (CL-721).

use crate::agents::page::Page;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
pub(super) struct DeliveryWatermark {
    pub(super) ts_nanos: i128,
    pub(super) id: String,
    pub(super) project_id: String,
}

impl DeliveryWatermark {
    pub(super) fn new(ts: OffsetDateTime, id: String, project_id: String) -> Self {
        Self {
            ts_nanos: ts.unix_timestamp_nanos(),
            id,
            project_id,
        }
    }

    pub(super) fn timestamp(&self) -> Result<OffsetDateTime, ReadError> {
        OffsetDateTime::from_unix_timestamp_nanos(self.ts_nanos)
            .map_err(|_| Error::CursorReset.into())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct MyWorkCursor {
    pub(super) suggestions_offset: Option<i64>,
    pub(super) projects_offset: Option<usize>,
    pub(super) queued_before: Option<DeliveryWatermark>,
    pub(super) queued_exhausted: bool,
    pub(super) acked_before: Option<DeliveryWatermark>,
    pub(super) acked_exhausted: bool,
    pub(super) section: Option<String>,
    pub(super) section_offset: Option<i64>,
}

impl MyWorkCursor {
    pub(super) fn open(page: &Page) -> Result<Self, ReadError> {
        let Some(raw) = page.open_my_work() else {
            let off = page.offset()?;
            let suggestions_offset = (off > 0).then_some(off);
            return Ok(Self {
                suggestions_offset,
                ..Self::default()
            });
        };
        let c: Self = serde_json::from_str(raw).map_err(|_| Error::CursorReset)?;
        if c.suggestions_offset.is_some_and(|n| n < 0) || c.section_offset.is_some_and(|n| n < 0) {
            return Err(Error::CursorReset.into());
        }
        Ok(c)
    }

    pub(super) fn suggestions_offset(&self) -> i64 {
        self.suggestions_offset.unwrap_or(0)
    }
    pub(super) fn projects_offset(&self) -> usize {
        self.projects_offset.unwrap_or(0)
    }
    pub(super) fn section_offset(&self, name: &str) -> i64 {
        if self.section.as_deref() == Some(name) {
            self.section_offset.unwrap_or(0).max(0)
        } else {
            0
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ContinuationSigner<'a> {
    pub(super) page: &'a Page,
    pub(super) explicit_project: Option<&'a str>,
    pub(super) limit: u8,
    pub(super) include_suggestions: bool,
}

impl<'a> ContinuationSigner<'a> {
    pub(super) fn seal(&self, c: &MyWorkCursor) -> Result<(String, Value), ReadError> {
        let raw = serde_json::to_string(c).map_err(|_| Error::Conflict)?;
        let tok = self.page.seal_my_work(&raw)?;
        Ok((tok.clone(), self.action(&tok)))
    }

    pub(super) fn seal_suggestions(&self, off: i64) -> Result<(String, Value), ReadError> {
        let tok = self.page.seal_offset(off)?;
        Ok((tok.clone(), self.action(&tok)))
    }

    pub(super) fn seal_section(
        &self,
        base: &MyWorkCursor,
        sec: &str,
        off: i64,
    ) -> Result<(String, Value), ReadError> {
        let mut next = base.clone();
        next.suggestions_offset = None;
        next.section = Some(sec.to_owned());
        next.section_offset = Some(off);
        self.seal(&next)
    }

    pub(super) fn action(&self, tok: &str) -> Value {
        let mut args = json!({"limit": self.limit, "include_suggestions": self.include_suggestions, "cursor": tok});
        if let Some(p) = self.explicit_project {
            args["project_id"] = json!(p);
        }
        json!({"tool": "my_work", "kind": "read", "arguments": args})
    }
}
