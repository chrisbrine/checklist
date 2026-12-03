use super::super::{Result, paths::parts, refusal, sqlite::Database};
use super::{Descriptor, Object};

pub(super) fn decode_objects(db: &Database<'_>) -> Result<()> {
    let lookup = |id| -> Result<String> {
        let mut row = db.query("SELECT value FROM strings WHERE id=?1")?;
        row.bind_integer(1, id)?;
        let row = row
            .next()?
            .ok_or_else(|| refusal("invalid compact string index"))?;
        Ok(row.text(0)?.into())
    };
    let optional = |id| {
        if id == -1 {
            Ok(None)
        } else {
            lookup(id).map(Some)
        }
    };
    let mut objects = db.query("SELECT id,data FROM object_input ORDER BY id")?;
    let mut used = db.query("UPDATE contents SET used=1 WHERE id=?1 AND used=0")?;
    while let Some(source) = objects.next()? {
        let [path, kind, sha, expected_size, executable, target, content]: [i64; 7] =
            serde_json::from_str(source.text(1)?)?;
        if !matches!(executable, 0 | 1) || expected_size < -1 {
            return Err(refusal("invalid compact descriptor"));
        }
        // The lookup must finish before the referenced contents row is updated.
        let (digest, size) = {
            let mut contents = db.query("SELECT digest,size FROM contents WHERE id=?1")?;
            contents.bind_integer(1, content)?;
            let found = contents
                .next()?
                .ok_or_else(|| refusal("invalid compact content index"))?;
            (found.integer(0)?, found.text(1)?.parse()?)
        };
        let object = Object {
            descriptor: Descriptor {
                relative_path: lookup(path)?,
                kind: lookup(kind)?,
                expected_sha256: optional(sha)?,
                expected_size: u64::try_from(expected_size).ok(),
                executable: executable == 1,
                link_target: optional(target)?,
            },
            sha256: lookup(digest)?,
            size,
        };
        insert_object(db, source.integer(0)?, &object)?;
        used.bind_integer(1, content)?;
        used.run()?;
    }
    if db
        .query("SELECT id FROM contents WHERE used=0 LIMIT 1")?
        .next()?
        .is_some()
    {
        return Err(refusal("unused compact content row"));
    }
    Ok(())
}

pub(super) fn insert_object(db: &Database<'_>, id: i64, object: &Object) -> Result<()> {
    let descriptor = &object.descriptor;
    let path = descriptor.relative_path.as_str();
    let names = parts(path)?;
    if names.len() < 2
        || !matches!(
            names[0].to_str()?,
            "objects" | "icons" | "source-captures" | "source-executions" | "staging"
        )
        || (names[0].as_c_str() == c"staging" && !path.starts_with("staging/attachment-imports/"))
    {
        return Err(refusal("unsafe or duplicate managed path"));
    }
    let mut insert = db.query("INSERT INTO objects VALUES (?1,?2,?3,?4,?5)")?;
    insert.bind(1, path)?;
    insert.bind_integer(2, id)?;
    insert.bind(3, &object.sha256)?;
    insert.bind(4, &object.size.to_string())?;
    insert.bind(5, &serde_json::to_string(descriptor)?)?;
    insert
        .run()
        .map_err(|_| refusal("unsafe or duplicate managed path"))
}

pub(super) fn index_authorities(db: &Database<'_>, compact: bool) -> Result<()> {
    let sql = if compact {
        "SELECT o.path,a.ordinal,s.value FROM authority_input a JOIN objects o ON o.source_id=a.object_id
         LEFT JOIN strings s ON s.id=a.value ORDER BY a.object_id,a.ordinal"
    } else {
        "SELECT o.path,a.ordinal,a.value FROM authority_input a JOIN objects o ON o.source_id=a.object_id
         ORDER BY a.object_id,a.ordinal"
    };
    let mut rows = db.query(sql)?;
    let mut attributed = db.query("INSERT INTO authorities VALUES (?1,?2,?3)")?;
    let mut single = db.query("INSERT INTO present VALUES (?1,?2)")?;
    let mut shared = db.query("INSERT INTO present VALUES (?1,?2) ON CONFLICT(authority) DO UPDATE SET path=excluded.path")?;
    while let Some(row) = rows.next()? {
        let path = row.text(0)?;
        let authority = row
            .maybe_text(2)?
            .ok_or_else(|| refusal("invalid compact authority index"))?;
        attributed.bind(1, path)?;
        attributed.bind_integer(2, row.integer(1)?)?;
        attributed.bind(3, authority)?;
        attributed
            .run()
            .map_err(|_| refusal("duplicate managed descriptor authority"))?;
        let insert = if authority.starts_with("storage_job:") {
            &mut shared
        } else {
            &mut single
        };
        insert.bind(1, authority)?;
        insert.bind(2, path)?;
        insert
            .run()
            .map_err(|_| refusal("multiple managed locators for one source reference"))?;
    }
    let mut missing = db.query(
        "SELECT o.path FROM objects o WHERE NOT EXISTS
        (SELECT 1 FROM authorities a WHERE a.path=o.path) LIMIT 1",
    )?;
    if missing.next()?.is_some() {
        return Err(refusal("missing managed descriptor authority"));
    }
    Ok(())
}

pub(super) fn insert_absence(db: &Database<'_>, authority: &str, reason: &str) -> Result<()> {
    let mut duplicate = db.query("SELECT reason FROM absences WHERE authority=?1 LIMIT 1")?;
    duplicate.bind(1, authority)?;
    if let Some(row) = duplicate.next()?
        && row.text(0)? != reason
    {
        return Err(refusal("duplicate managed absence authority"));
    }
    let mut insert = db.query("INSERT INTO absences(authority,reason) VALUES (?1,?2)")?;
    insert.bind(1, authority)?;
    insert.bind(2, reason)?;
    insert.run()
}
