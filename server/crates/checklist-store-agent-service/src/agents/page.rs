use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_projects::ResourceView;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

const PREFIX: &str = "agents2.";
const PAGE_BYTES: usize = 256 * 1024;
const MAX_CURSOR_BYTES: usize = 8192;
const NONCE_BYTES: usize = 12;

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Boundary {
    pub project: String,
    pub task: String,
    pub time: i64,
    pub id: String,
}

#[derive(Deserialize, Serialize)]
struct Continuation {
    after: Boundary,
    digest: String,
    issued_at: i64,
}

pub(super) struct PageRow {
    pub boundary: Boundary,
    pub item: Value,
}

pub(crate) struct Page {
    cipher: aead::LessSafeKey,
    scope: Digest,
    limit: usize,
    cursor: Option<Continuation>,
}

pub(super) fn limit(requested: Option<u8>) -> Result<u8, Error> {
    let lim = requested.unwrap_or(25);
    if !(1..=50).contains(&lim) {
        return Err(Error::InvalidInput);
    }
    Ok(lim)
}

impl Page {
    pub(crate) fn new(
        key: &[u8; 32],
        scope: &Value,
        limit: u8,
        cursor: Option<&str>,
    ) -> Result<Self, Error> {
        let scope = Digest::canonical(&("checklist:agents:page:v2", scope))?;
        let uk = aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| Error::Conflict)?;
        let mut page = Self {
            cipher: aead::LessSafeKey::new(uk),
            scope,
            limit: usize::from(limit),
            cursor: None,
        };
        page.cursor = cursor.map(|c| page.open(c)).transpose()?;
        Ok(page)
    }

    pub(crate) fn offset(&self) -> Result<i64, Error> {
        let Some(c) = &self.cursor else {
            return Ok(0);
        };
        if c.after.time < 0 {
            return Err(Error::CursorReset);
        }
        Ok(c.after.time)
    }

    pub(super) fn after(&self) -> Option<&Boundary> {
        self.cursor.as_ref().map(|c| &c.after)
    }

    pub(super) fn finish(
        &self,
        digest: &[u8],
        rows: impl IntoIterator<Item = PageRow>,
        mut send_target: Option<Value>,
    ) -> Result<ResourceView, Error> {
        let dig = URL_SAFE_NO_PAD.encode(digest);
        if self.cursor.as_ref().is_some_and(|p| p.digest != dig) {
            return Err(Error::CursorReset);
        }
        let (sel, more) = select_page_rows(self.limit, rows)?;
        let next = if more {
            Some(self.seal(&sel.last().ok_or(Error::Conflict)?.boundary, &dig)?)
        } else {
            None
        };
        let items: Vec<_> = sel.into_iter().map(|r| r.item).collect();
        let mut data = json!({"items":items,"has_more":more,"next_cursor":next});
        if let Some(t) = send_target.take() {
            data["send_target"] = t;
        }
        let etag = checklist_store_projects::resource_etag(
            &json!(self.scope),
            "agents",
            None,
            &json!(self.after()),
            &data,
            Some(&dig),
        )?;
        Ok(ResourceView { data, etag })
    }

    fn open(&self, tok: &str) -> Result<Continuation, Error> {
        let enc = tok
            .strip_prefix(PREFIX)
            .filter(|_| tok.len() <= MAX_CURSOR_BYTES)
            .ok_or(Error::CursorReset)?;
        let mut wire = URL_SAFE_NO_PAD
            .decode(enc)
            .map_err(|_| Error::CursorReset)?;
        let (nonce, data) = wire
            .split_at_mut_checked(NONCE_BYTES)
            .ok_or(Error::CursorReset)?;
        let n = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::CursorReset)?;
        let pt = self
            .cipher
            .open_in_place(n, aead::Aad::from(self.scope.as_bytes()), data)
            .map_err(|_| Error::CursorReset)?;
        let c: Continuation = serde_json::from_slice(pt).map_err(|_| Error::CursorReset)?;
        if !(0..=86_400).contains(&now().saturating_sub(c.issued_at)) {
            return Err(Error::CursorReset);
        }
        Ok(c)
    }

    fn seal(&self, after: &Boundary, digest: &str) -> Result<String, Error> {
        let mut nonce = [0; NONCE_BYTES];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| Error::Conflict)?;
        let mut data =
            serde_json::to_vec(&json!({"after":after,"digest":digest,"issued_at":now()}))
                .map_err(|_| Error::Conflict)?;
        let n = aead::Nonce::assume_unique_for_key(nonce);
        self.cipher
            .seal_in_place_append_tag(n, aead::Aad::from(self.scope.as_bytes()), &mut data)
            .map_err(|_| Error::Conflict)?;
        let tok = format!(
            "{PREFIX}{}",
            URL_SAFE_NO_PAD.encode([nonce.as_slice(), &data].concat())
        );
        if tok.len() > MAX_CURSOR_BYTES {
            return Err(Error::Conflict);
        }
        Ok(tok)
    }

    pub(crate) fn open_my_work(&self) -> Option<&str> {
        let c = self.cursor.as_ref()?;
        (c.digest == "my_work_v2").then_some(c.after.task.as_str())
    }

    pub(crate) fn seal_my_work(&self, payload: &str) -> Result<String, Error> {
        let b = Boundary {
            project: "my_work_v2".into(),
            task: payload.into(),
            time: 0,
            id: String::new(),
        };
        self.seal(&b, "my_work_v2")
    }
}

fn select_page_rows(
    limit: usize,
    rows: impl IntoIterator<Item = PageRow>,
) -> Result<(Vec<PageRow>, bool), Error> {
    let mut rows = rows.into_iter().peekable();
    let mut sel = Vec::with_capacity(limit);
    let mut budget = PAGE_BYTES - MAX_CURSOR_BYTES - 512;
    while sel.len() < limit {
        let Some(r) = rows.peek() else { break };
        let n = serde_json::to_vec(&r.item)
            .map_err(|_| Error::Conflict)?
            .len()
            + 1;
        if n > budget {
            break;
        }
        budget -= n;
        sel.push(rows.next().ok_or(Error::Conflict)?);
    }
    let more = rows.peek().is_some();
    Ok((sel, more))
}

fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}
