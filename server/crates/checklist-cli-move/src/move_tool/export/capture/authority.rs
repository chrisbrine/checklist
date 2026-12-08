use super::super::{Result, paths::parts, refusal, sha256, sqlite::Database};
use super::{ManagedReference, metadata};
use serde_json::Value;
use std::{
    cell::OnceCell,
    collections::{BTreeMap, VecDeque},
};

// One managed path has up to three owner records, and adjacent paths share
// them. Keep a few parsed records so alternating owners do not re-parse.
const CACHED_RECORDS: usize = 8;

pub(super) struct Authorities<'a, 'db> {
    db: &'a Database<'db>,
    // Most recently used first.
    recent: VecDeque<Record>,
}

struct Record {
    family: String,
    id: String,
    project: Option<String>,
    data: Value,
    files: OnceCell<BTreeMap<String, usize>>,
}

impl<'a, 'db> Authorities<'a, 'db> {
    pub(super) fn new(db: &'a Database<'db>) -> Self {
        Self {
            db,
            recent: VecDeque::new(),
        }
    }

    pub(super) fn reference(&mut self, authority: &str) -> Result<ManagedReference> {
        self.resolve(authority).map(|(reference, _)| reference)
    }

    pub(super) fn absent_path(&mut self, authority: &str) -> Result<Option<(String, String)>> {
        let (reference, record) = self.resolve(authority)?;
        match record {
            Some(record) => record.absent_path(&reference.representation),
            None => Ok(None),
        }
    }

    fn resolve(&mut self, authority: &str) -> Result<(ManagedReference, Option<&Record>)> {
        let (family, tail) = authority
            .split_once(':')
            .ok_or_else(|| refusal("invalid managed authority"))?;
        let resolved = match family {
            "metadata" => resolve_catalog(self.db, family, tail)?.map(|value| (value, None)),
            "attachment" | "project" | "source_capture" | "manifest" | "storage_job"
            | "source_execution" => resolve_record(self, family, tail)?,
            _ => None,
        };
        resolved
            .ok_or_else(|| refusal("managed inventory authority has no recognized scoped source"))
    }

    fn load_record(&mut self, family: &str, id: &str) -> Result<bool> {
        if let Some(index) = self
            .recent
            .iter()
            .position(|record| record.family == family && record.id == id)
        {
            let record = self.recent.remove(index).expect("cached record index");
            self.recent.push_front(record);
            return Ok(true);
        }
        let mut query = self
            .db
            .query("SELECT project_id,data FROM records WHERE id=?1 AND type=?2")?;
        query.bind(1, id)?;
        query.bind(2, family)?;
        let Some(row) = query.next()? else {
            return Ok(false);
        };
        self.recent.push_front(Record {
            family: family.into(),
            id: id.into(),
            project: row.maybe_text(0)?.map(str::to_owned),
            data: super::super::projection::parse(row.text(1)?)?,
            files: OnceCell::new(),
        });
        self.recent.truncate(CACHED_RECORDS);
        Ok(true)
    }
}

// Always try the longest exact scoped ID first. The immutable snapshot
// lets adjacent authorities reuse cached parsed records even with colon IDs.
fn resolve_record<'a>(
    authorities: &'a mut Authorities<'_, '_>,
    family: &str,
    tail: &str,
) -> Result<Option<(ManagedReference, Option<&'a Record>)>> {
    let mut ends = tail.match_indices(':').map(|(i, _)| i).collect::<Vec<_>>();
    ends.push(tail.len());
    for end in ends.into_iter().rev() {
        if authorities.load_record(family, &tail[..end])? {
            let record = authorities.recent.front().expect("loaded scoped record");
            let representation = tail.get(end + 1..).unwrap_or("");
            return Ok(Some((record.reference(representation), Some(record))));
        }
    }
    Ok(None)
}

fn resolve_catalog(
    db: &Database<'_>,
    family: &str,
    tail: &str,
) -> Result<Option<ManagedReference>> {
    let (key, representation) = tail
        .rsplit_once(':')
        .ok_or_else(|| refusal("invalid historical catalog authority"))?;
    if key.starts_with("backup-historical-catalog:")
        && representation == "historical_catalog"
        && let Some(value) = metadata(db, key)?
    {
        super::super::projection::parse(&value)?;
        return Ok(Some(ManagedReference {
            family: family.into(),
            source_ref: key.into(),
            representation: representation.into(),
            project_id: None,
            ticket_id: None,
        }));
    }
    Ok(None)
}

impl Record {
    fn reference(&self, representation: &str) -> ManagedReference {
        let ticket_id = if self.data["cause"] == "media_round_delete" {
            None
        } else {
            self.data["task_id"].as_str().map(str::to_owned)
        };
        ManagedReference {
            family: self.family.clone(),
            source_ref: self.id.clone(),
            representation: representation.into(),
            project_id: self.project.clone(),
            ticket_id,
        }
    }

    fn absent_path(&self, representation: &str) -> Result<Option<(String, String)>> {
        let capture = match self.family.as_str() {
            "manifest" => &self.data["evidence"]["source_capture"],
            "source_capture" => &self.data,
            _ => return Ok(None),
        };
        let Some((id, file)) = representation.split_once(':') else {
            return Ok(None);
        };
        let Some(base) = capture["snapshot_path"].as_str() else {
            return Ok(None);
        };
        let Some(index) = base
            .split('/')
            .collect::<Vec<_>>()
            .iter()
            .rposition(|part| *part == "source-captures")
        else {
            return Ok(None);
        };
        if capture["id"] != id {
            return Ok(None);
        }
        let Some(descriptor) = self.file_descriptor(capture, file) else {
            return Ok(None);
        };
        let Some(target) = absent_target(descriptor)? else {
            return Ok(None);
        };
        let relative = base.split('/').skip(index).collect::<Vec<_>>().join("/") + "/" + file;
        parts(&relative)?;
        Ok(Some((relative, target.to_owned())))
    }

    fn file_descriptor<'a>(&self, capture: &'a Value, path: &str) -> Option<&'a Value> {
        let files = capture["files"].as_array()?;
        let positions = self.files.get_or_init(|| file_positions(files));
        positions.get(path).and_then(|index| files.get(*index))
    }
}

fn file_positions(files: &[Value]) -> BTreeMap<String, usize> {
    let mut positions = BTreeMap::new();
    for (index, file) in files.iter().enumerate() {
        if let Some(path) = file["path"].as_str() {
            positions.entry(path.to_owned()).or_insert(index);
        }
    }
    positions
}

fn absent_target(descriptor: &Value) -> Result<Option<&str>> {
    match descriptor["kind"].as_str() {
        Some("file") => Ok(Some("")),
        Some("symlink") => {
            let target = descriptor["target"]
                .as_str()
                .ok_or_else(|| refusal("settled capture link lacks its SQLite link text"))?;
            validate_link_text(target)?;
            if descriptor["sha256"] != sha256(target.as_bytes()) {
                return Err(refusal("settled capture link digest differs"));
            }
            Ok(Some(target))
        }
        _ => Ok(None),
    }
}

pub(super) fn validate_link_text(target: &str) -> Result<()> {
    if target.is_empty() || target.starts_with('/') || target.contains('\0') || target.len() > 4096
    {
        return Err(refusal("unsafe captured link text"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::OpenOptionsExt as _};

    #[test]
    fn cached_authorities_keep_longest_scoped_ids_and_record_local_descriptors() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("checklist-authorities-{}", uuid::Uuid::new_v4()));
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        fs::remove_file(path)?;
        let db = Database::scratch(&file)?;
        db.execute(cr#"
            CREATE TABLE records (id TEXT PRIMARY KEY, type TEXT, project_id TEXT, data TEXT);
            INSERT INTO records VALUES
            ('capture','source_capture','first',
             '{"id":"capture","snapshot_path":"source-captures/first","files":[{"path":"file","kind":"file"}]}'),
            ('capture:long','source_capture','second',
             '{"id":"long","snapshot_path":"source-captures/second","files":[{"path":"file","kind":"symlink","target":"bad-digest"}]}');
        "#)?;
        let mut authority = Authorities::new(&db);
        let short = "source_capture:capture:capture:file";
        let long = "source_capture:capture:long:long:file";
        let first = Some(("source-captures/first/file".into(), String::new()));
        assert_eq!(authority.absent_path(short)?, first);
        assert_eq!(
            authority.reference(long)?.project_id.as_deref(),
            Some("second")
        );
        assert!(authority.absent_path(long).is_err());
        assert_eq!(authority.absent_path(short)?, first);
        assert!(authority.reference("storage_job:capture:original").is_err());
        Ok(())
    }
}
