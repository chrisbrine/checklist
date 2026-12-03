use super::super::super::{
    Result, projection::parse, public_error, refusal, scoped, sha256, sqlite::Database,
};
use super::super::required;
use super::{
    count, descriptor_objects,
    receipt::{FirstReply, validate_first_reply_files},
    same_descriptor_order,
};
use serde_json::Value;

pub(super) struct Page<'a> {
    pub(super) parent: &'a str,
    pub(super) generation: &'a str,
    offset: usize,
    objects: &'a [Value],
    has_initial_files: bool,
}

impl<'a> Page<'a> {
    pub(super) fn read(id: &str, value: &'a Value) -> Result<Self> {
        let objects = descriptor_objects(&value["objects"])?;
        if value["kind"] != "ticket_object_delete"
            || value["cause"] != "descriptor_page"
            || value["state"] != "descriptor_page"
            || objects.is_empty()
            || objects.len() > 512
        {
            return Err(refusal("invalid descriptor page"));
        }
        let initial = value.get("media_initial_files");
        if let Some(initial) = initial {
            let files = initial
                .as_array()
                .ok_or_else(|| refusal("invalid initial media files"))?;
            validate_first_reply_files(files)?;
            if !same_descriptor_order(files, objects) {
                return Err(refusal("initial media files differ from descriptor order"));
            }
        }
        let parent = required(value, "page_parent")?;
        let generation = required(value, "page_generation")?;
        let offset = count(value, "page_offset")?;
        if id != format!("{}{offset:016x}", prefix(parent, generation)) {
            return Err(refusal(
                "descriptor page ID disagrees with its parent, generation or offset",
            ));
        }
        Ok(Self {
            parent,
            generation,
            offset,
            objects,
            has_initial_files: initial.is_some(),
        })
    }

    fn check_reply(&self, reply: Option<&FirstReply>, key: &str, next: usize) -> Result<usize> {
        if matches!(reply, Some(FirstReply::Graph)) && !self.has_initial_files {
            return Err(scoped(
                "storage_job",
                key,
                "media graph descriptor page lacks initial files",
            ));
        }
        let end = next
            .checked_add(self.objects.len())
            .ok_or_else(|| refusal("descriptor count overflow"))?;
        if let Some(FirstReply::Inline(files)) = reply
            && !files
                .get(next..end)
                .is_some_and(|files| same_descriptor_order(files, self.objects))
        {
            return Err(scoped(
                "storage_job",
                key,
                "media deletion first reply differs from active descriptor pages",
            ));
        }
        Ok(end)
    }
}

pub(super) fn validate_descriptor_extent(
    db: &Database<'_>,
    id: &str,
    project: &str,
    value: &Value,
    reply: Option<&FirstReply>,
) -> Result<()> {
    let generation = required(value, "descriptor_page_generation")?;
    let prefix = prefix(id, generation);
    if value["descriptor_page_prefix"] != prefix {
        return Err(refusal("invalid activated descriptor prefix"));
    }
    let count = count(value, "descriptor_count")?;
    if count == 0 {
        return Err(refusal("active descriptor generation is empty"));
    }
    let mut rows = db.query(
        "SELECT id,project_id,data FROM records WHERE id>=?1 AND id<?2 AND type='storage_job' ORDER BY id",
    )?;
    rows.bind(1, &prefix)?;
    rows.bind(2, &format!("{prefix}~"))?;
    let mut next = 0_usize;
    while let Some(row) = rows.next()? {
        let key = row.text(0)?;
        let data = parse(row.text(2)?)?;
        let page = Page::read(key, &data)
            .map_err(|error| scoped("storage_job", key, &public_error(error.as_ref())))?;
        if row.maybe_text(1)? != Some(project)
            || page.parent != id
            || page.generation != generation
            || page.offset != next
        {
            return Err(scoped(
                "storage_job",
                key,
                "page is outside the settled scoped parent or active generation",
            ));
        }
        next = page.check_reply(reply, key, next)?;
    }
    if next == 0 && count != 0 {
        return Err(refusal("missing active descriptor pages"));
    }
    if next != count {
        return Err(refusal("descriptor count differs from settled receipt"));
    }
    if let Some(FirstReply::Inline(files)) = reply
        && files.len() != next
    {
        return Err(refusal(
            "media deletion first reply differs from active descriptor pages",
        ));
    }
    Ok(())
}

fn prefix(id: &str, generation: &str) -> String {
    format!("ticket-byte-page:{}:{generation}:", sha256(id.as_bytes()))
}
