//! Scoped AEAD continuation cursors for bounded `my_work` sections (CL-721, CL-1006).

use crate::agents::page::Page;
pub(super) use checklist_domain::my_work_cursor::{
    PagedValues, ProjectMeta, QUEUE_NAMES, SectionKey,
};
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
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
        let e = |_| ReadError::from(Error::CursorReset);
        OffsetDateTime::from_unix_timestamp_nanos(self.ts_nanos).map_err(e)
    }
}

pub(super) type KeyParts<'a> = (
    Option<i32>,
    Option<i64>,
    Option<OffsetDateTime>,
    Option<bool>,
    Option<&'a str>,
    Option<&'a str>,
);

fn need<T>(m: &str, c: char, v: Option<T>) -> Result<Option<T>, ReadError> {
    if !m.contains(c) {
        return Ok(None);
    }
    v.map(Some).ok_or_else(|| Error::CursorReset.into())
}

pub(super) fn ts_key(t: OffsetDateTime, id: String) -> SectionKey {
    SectionKey(None, None, Some(t.unix_timestamp_nanos()), None, None, id)
}

pub(super) fn open_key<'a>(
    key: Option<&'a SectionKey>,
    m: &str,
) -> Result<KeyParts<'a>, ReadError> {
    let Some(k) = key else {
        return Ok((None, None, None, None, None, None));
    };
    if k.5.is_empty() {
        return Err(Error::CursorReset.into());
    }
    let t = match need(m, 't', k.2)? {
        Some(ns) => {
            Some(OffsetDateTime::from_unix_timestamp_nanos(ns).map_err(|_| Error::CursorReset)?)
        }
        None => None,
    };
    Ok((
        need(m, 'p', k.0)?,
        need(m, 'n', k.1)?,
        t,
        need(m, 'b', k.3)?,
        need(m, 's', k.4.as_deref())?,
        Some(&k.5),
    ))
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct MyWorkCursor {
    pub(super) suggestions_after: Option<SectionKey>,
    pub(super) projects_offset: Option<usize>,
    pub(super) queued_before: Option<DeliveryWatermark>,
    pub(super) queued_exhausted: bool,
    pub(super) acked_before: Option<DeliveryWatermark>,
    pub(super) acked_exhausted: bool,
    pub(super) section_offsets: BTreeMap<String, i64>,
    pub(super) section_after: BTreeMap<String, SectionKey>,
}

impl MyWorkCursor {
    pub(super) fn open(page: &Page) -> Result<Self, ReadError> {
        let Some(raw) = page.open_my_work() else {
            return (page.offset()? == 0)
                .then(Self::default)
                .ok_or_else(|| Error::CursorReset.into());
        };
        let c: Self = serde_json::from_str(raw).map_err(|_| Error::CursorReset)?;
        if c.section_offsets.values().any(|&n| n < 0) {
            return Err(Error::CursorReset.into());
        }
        Ok(c)
    }
    pub(super) fn projects_offset(&self) -> usize {
        self.projects_offset.unwrap_or(0)
    }
    pub(super) fn section_offset(&self, n: &str) -> i64 {
        self.section_offsets.get(n).copied().unwrap_or(0).max(0)
    }
    pub(super) fn section_after(&self, n: &str) -> Option<&SectionKey> {
        self.section_after.get(n)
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
        let mut a = json!({"limit": self.limit, "include_suggestions": self.include_suggestions, "cursor": tok});
        if let Some(p) = self.explicit_project {
            a["project_id"] = json!(p);
        }
        Ok((
            tok,
            checklist_store_core::next_actions::continuation_read(a),
        ))
    }
    pub(super) fn seal_suggestions(
        &self,
        b: &MyWorkCursor,
        k: SectionKey,
    ) -> Result<(String, Value), ReadError> {
        let c = MyWorkCursor {
            suggestions_after: Some(k),
            projects_offset: b.projects_offset,
            ..Default::default()
        };
        self.seal(&c)
    }
    pub(super) fn seal_section(
        &self,
        b: &MyWorkCursor,
        sec: &str,
        off: Option<i64>,
        key: Option<SectionKey>,
    ) -> Result<(String, Value), ReadError> {
        let mut next = b.clone();
        next.suggestions_after = None;
        if let Some(o) = off {
            next.section_offsets.insert(sec.to_owned(), o);
        }
        if let Some(k) = key {
            next.section_after.insert(sec.to_owned(), k);
        }
        self.seal(&next)
    }
}

#[derive(Clone, Copy)]
pub(super) struct QueueScope<'a> {
    pub(super) session_id: &'a str,
    pub(super) project_ids: &'a [String],
    pub(super) limit: i64,
}

pub(super) type QueueKeys = (
    (Option<OffsetDateTime>, Option<String>),
    (Option<i32>, Option<String>, Option<String>),
    (Option<String>, Option<String>),
    (Option<i64>, Option<String>),
    (Option<i32>, Option<i64>, Option<String>),
    (Option<i32>, Option<OffsetDateTime>, Option<String>),
    (Option<i32>, Option<i64>, Option<String>),
);

pub(super) fn decode_queue_keys(cur: &MyWorkCursor) -> Result<QueueKeys, ReadError> {
    let sk = |n, m| open_key(cur.section_after(n), m);
    let (_, _, at, _, _, ai) = sk("answered_requests", "t")?;
    let (bp, _, _, _, bk, bi) = sk("blocked_coworkers", "ps")?;
    let (_, _, _, _, rk, ri) = sk("returned_reviews", "s")?;
    let (_, fn_, _, _, _, fi) = sk("failed_cleanups", "n")?;
    let (pp, pn, _, _, _, pi) = sk("planned_assignments", "pn")?;
    let (ep, _, et, _, _, ei) = sk("eligible_reviews", "pt")?;
    let (sp, sn, _, _, _, si) = open_key(cur.suggestions_after.as_ref(), "pn")?;
    let o = |s: Option<&str>| s.map(str::to_owned);
    Ok((
        (at, o(ai)),
        (bp, o(bk), o(bi)),
        (o(rk), o(ri)),
        (fn_, o(fi)),
        (pp, pn, o(pi)),
        (ep, et, o(ei)),
        (sp, sn, o(si)),
    ))
}
