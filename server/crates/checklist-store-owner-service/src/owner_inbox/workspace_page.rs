use super::WorkspaceCursorKey;
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use serde_json::{Value, json};

pub(super) fn open_offset(
    key: &WorkspaceCursorKey,
    scope: &Digest,
    cursor: Option<&str>,
) -> Result<(i64, Option<String>), Error> {
    let Some(cursor) = cursor else {
        return Ok((0, None));
    };
    let boundary = key.open(scope, cursor)?;
    let offset = boundary
        .after
        .1
        .parse::<i64>()
        .map_err(|_| Error::CursorReset)?;
    if offset < 0 {
        return Err(Error::CursorReset);
    }
    Ok((offset, Some(boundary.snapshot)))
}

pub(super) struct PageLinks<'a> {
    pub key: &'a WorkspaceCursorKey,
    pub scope: &'a Digest,
    pub basis: &'a str,
    pub limit: i64,
    pub offset: i64,
}

impl PageLinks<'_> {
    pub(super) fn project(
        self,
        surface: &str,
        rows: Vec<Value>,
        total: i64,
    ) -> Result<Value, Error> {
        if self.offset > 0 && rows.is_empty() {
            return Err(Error::CursorReset);
        }
        let next = self.offset + rows.len() as i64;
        let next = (next < total).then(|| self.seal(next)).transpose()?;
        let previous = (self.offset > 0)
            .then(|| self.seal((self.offset - self.limit).max(0)))
            .transpose()?;
        Ok(
            json!({"workspace_version":1,"surface":surface,"total":total,"rows":rows,
            "has_more":next.is_some(),"next_cursor":next,"previous_cursor":previous}),
        )
    }

    fn seal(&self, offset: i64) -> Result<String, Error> {
        self.key.seal(
            self.scope,
            (0, offset.to_string(), String::new()),
            self.basis.to_owned(),
        )
    }
}
