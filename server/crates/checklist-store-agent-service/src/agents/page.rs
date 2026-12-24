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
    let limit = requested.unwrap_or(25);
    if !(1..=50).contains(&limit) {
        return Err(Error::InvalidInput);
    }
    Ok(limit)
}

impl Page {
    pub(crate) fn new(
        key: &[u8; 32],
        scope: &Value,
        limit: u8,
        cursor: Option<&str>,
    ) -> Result<Self, Error> {
        let scope = Digest::canonical(&("checklist:agents:page:v2", scope))?;
        let cipher = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| Error::Conflict)?,
        );
        let mut page = Self {
            cipher,
            scope,
            limit: usize::from(limit),
            cursor: None,
        };
        page.cursor = cursor.map(|cursor| page.open(cursor)).transpose()?;
        Ok(page)
    }

    pub(crate) fn offset(&self) -> Result<i64, Error> {
        let Some(cursor) = &self.cursor else {
            return Ok(0);
        };
        if cursor.after.time < 0 {
            return Err(Error::CursorReset);
        }
        Ok(cursor.after.time)
    }

    pub(crate) fn seal_offset(&self, offset: i64) -> Result<String, Error> {
        let boundary = Boundary {
            time: offset,
            ..Boundary::default()
        };
        self.seal(&boundary, "offset")
    }

    pub(super) fn after(&self) -> Option<&Boundary> {
        self.cursor.as_ref().map(|cursor| &cursor.after)
    }

    pub(super) fn finish(
        &self,
        digest: &[u8],
        rows: impl IntoIterator<Item = PageRow>,
        mut send_target: Option<Value>,
    ) -> Result<ResourceView, Error> {
        let digest = URL_SAFE_NO_PAD.encode(digest);
        if self
            .cursor
            .as_ref()
            .is_some_and(|page| page.digest != digest)
        {
            return Err(Error::CursorReset);
        }

        let mut rows = rows.into_iter().peekable();
        let mut selected = Vec::with_capacity(self.limit);
        // This leaves room for the entire envelope and maximum-size cursor.
        let mut budget = PAGE_BYTES - MAX_CURSOR_BYTES - 512;
        while selected.len() < self.limit {
            let Some(row) = rows.peek() else { break };
            let bytes = serde_json::to_vec(&row.item)
                .map_err(|_| Error::Conflict)?
                .len()
                + 1;
            if bytes > budget {
                break;
            }
            budget -= bytes;
            selected.push(rows.next().ok_or(Error::Conflict)?);
        }
        let has_more = rows.peek().is_some();
        let next_cursor = if has_more {
            let after = &selected.last().ok_or(Error::Conflict)?.boundary;
            Some(self.seal(after, &digest)?)
        } else {
            None
        };
        let items: Vec<_> = selected.into_iter().map(|row| row.item).collect();
        let mut data = json!({"items":items,"has_more":has_more,"next_cursor":next_cursor});
        if let Some(target) = send_target.take() {
            data["send_target"] = target;
        }
        let etag = checklist_store_projects::resource_etag(
            &json!(self.scope),
            "agents",
            None,
            &json!(self.after()),
            &data,
            Some(&digest),
        )?;
        Ok(ResourceView { data, etag })
    }

    fn open(&self, token: &str) -> Result<Continuation, Error> {
        let encoded = token
            .strip_prefix(PREFIX)
            .filter(|_| token.len() <= MAX_CURSOR_BYTES)
            .ok_or(Error::CursorReset)?;
        let mut wire = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| Error::CursorReset)?;
        let (nonce, data) = wire
            .split_at_mut_checked(NONCE_BYTES)
            .ok_or(Error::CursorReset)?;
        let plaintext = self
            .cipher
            .open_in_place(
                aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::CursorReset)?,
                aead::Aad::from(self.scope.as_bytes()),
                data,
            )
            .map_err(|_| Error::CursorReset)?;
        let cursor: Continuation =
            serde_json::from_slice(plaintext).map_err(|_| Error::CursorReset)?;
        if !(0..=86_400).contains(&now().saturating_sub(cursor.issued_at)) {
            return Err(Error::CursorReset);
        }
        Ok(cursor)
    }

    fn seal(&self, after: &Boundary, digest: &str) -> Result<String, Error> {
        let mut nonce = [0; NONCE_BYTES];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| Error::Conflict)?;
        let mut data =
            serde_json::to_vec(&json!({"after":after,"digest":digest,"issued_at":now()}))
                .map_err(|_| Error::Conflict)?;
        self.cipher
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(self.scope.as_bytes()),
                &mut data,
            )
            .map_err(|_| Error::Conflict)?;
        let token = format!(
            "{PREFIX}{}",
            URL_SAFE_NO_PAD.encode([nonce.as_slice(), &data].concat())
        );
        if token.len() > MAX_CURSOR_BYTES {
            return Err(Error::Conflict);
        }
        Ok(token)
    }

    pub(crate) fn open_my_work(&self) -> Option<&str> {
        let cursor = self.cursor.as_ref()?;
        (cursor.digest == "my_work_v2").then_some(cursor.after.task.as_str())
    }

    pub(crate) fn seal_my_work(&self, payload: &str) -> Result<String, Error> {
        let boundary = Boundary {
            project: "my_work_v2".into(),
            task: payload.into(),
            time: 0,
            id: String::new(),
        };
        self.seal(&boundary, "my_work_v2")
    }
}

fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}
