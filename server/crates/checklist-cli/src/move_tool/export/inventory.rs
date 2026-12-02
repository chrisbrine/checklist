use super::{
    Result,
    paths::parts,
    refusal,
    sqlite::{Database, Rows},
};
use serde::{
    Deserialize, Serialize,
    de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use std::{fmt, io::Read, marker::PhantomData};

const MAX_ENTRIES: usize = 500_000;
const MAX_EXPANDED_BYTES: usize = 512 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Descriptor {
    pub(super) relative_path: String,
    pub(super) kind: String,
    #[serde(rename = "expectedSHA256")]
    pub(super) expected_sha256: Option<String>,
    pub(super) expected_size: Option<u64>,
    pub(super) executable: bool,
    pub(super) link_target: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Object {
    pub(super) descriptor: Descriptor,
    pub(super) sha256: String,
    pub(super) size: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Absence {
    authority: String,
    reason: String,
}

// The compact Swift tables refer to one another by numeric index. Keep those
// lookups, path and authority indexes, and projected rows in private staging.
// No input array is deserialized as a whole.
pub(super) fn stage(db: &Database<'_>, source: impl Read, format: u32) -> Result<()> {
    db.execute(c"
        CREATE TABLE strings (id INTEGER PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE contents (id INTEGER PRIMARY KEY, digest INTEGER NOT NULL, size TEXT NOT NULL, used INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE object_input (id INTEGER PRIMARY KEY, data TEXT NOT NULL);
        CREATE TABLE reasons (id INTEGER PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE compact_absences (id INTEGER PRIMARY KEY, reason INTEGER NOT NULL, authority TEXT NOT NULL);
        CREATE TABLE authority_input (object_id INTEGER, ordinal INTEGER, value NOT NULL, PRIMARY KEY(object_id,ordinal)) WITHOUT ROWID;
        CREATE TABLE objects (path TEXT PRIMARY KEY, source_id INTEGER NOT NULL UNIQUE, digest TEXT NOT NULL, size TEXT NOT NULL, descriptor TEXT NOT NULL) WITHOUT ROWID;
        CREATE TABLE authorities (path TEXT, ordinal INTEGER, authority TEXT NOT NULL, PRIMARY KEY(path,ordinal), UNIQUE(path,authority)) WITHOUT ROWID;
        CREATE INDEX objects_digest ON objects(digest, path);
        CREATE TABLE present (authority TEXT PRIMARY KEY, path TEXT NOT NULL) WITHOUT ROWID;
        CREATE TABLE absences (id INTEGER PRIMARY KEY, authority TEXT NOT NULL, reason TEXT NOT NULL);
        CREATE INDEX absence_authority ON absences(authority, id);
        CREATE TABLE external (id INTEGER PRIMARY KEY, authority TEXT NOT NULL UNIQUE);
        CREATE TABLE missing_paths (path TEXT PRIMARY KEY) WITHOUT ROWID;
        CREATE TABLE inventory (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
        BEGIN;
    ")?;
    let mut deserializer = serde_json::Deserializer::from_reader(source);
    Section {
        db,
        kind: Kind::Manifest(format),
    }
    .deserialize(&mut deserializer)?;
    deserializer.end()?;
    if format == 1 {
        let mut rows = db.query("SELECT id,data FROM object_input ORDER BY id")?;
        while let Some(row) = rows.next()? {
            insert_object(db, row.integer(0)?, &serde_json::from_str(row.text(1)?)?)?;
        }
    } else {
        decode_objects(db)?;
    }
    index_authorities(db, format > 1)?;
    if format == 3 {
        let mut rows = db.query("SELECT a.authority,r.value FROM compact_absences a LEFT JOIN reasons r ON r.id=a.reason ORDER BY a.id")?;
        while let Some(row) = rows.next()? {
            let reason = row
                .maybe_text(1)?
                .ok_or_else(|| refusal("invalid compact absence reason index"))?;
            insert_absence(db, row.text(0)?, reason)?;
        }
    }
    db.execute(c"COMMIT")
}

#[derive(Clone, Copy)]
enum Kind {
    Manifest(u32),
    Objects,
    Absences,
}

struct Section<'a> {
    db: &'a Database<'a>,
    kind: Kind,
}

impl<'de> DeserializeSeed<'de> for Section<'_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, input: D) -> std::result::Result<(), D::Error> {
        input.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Section<'_> {
    type Value = ();

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a Swift managed inventory object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<(), A::Error> {
        let mut remaining = match self.kind {
            Kind::Manifest(_) | Kind::Objects => 0b111,
            Kind::Absences => 0b11,
        };
        while let Some(key) = map.next_key::<String>()? {
            let bit = match (self.kind, key.as_str()) {
                (Kind::Manifest(_), "objects")
                | (Kind::Objects, "strings")
                | (Kind::Absences, "reasons") => 1,
                (Kind::Manifest(_), "unavailable")
                | (Kind::Objects, "contents")
                | (Kind::Absences, "entries") => 2,
                (Kind::Manifest(_), "externalReferences") | (Kind::Objects, "entries") => 4,
                (Kind::Manifest(_), _) => {
                    map.next_value::<IgnoredAny>()?;
                    continue;
                }
                _ => return Err(de::Error::custom("unknown compact inventory field")),
            };
            if remaining & bit == 0 {
                return Err(de::Error::custom("duplicate managed inventory field"));
            }
            remaining ^= bit;
            self.read_field(&mut map, bit)?;
        }
        if remaining != 0 {
            return Err(de::Error::custom("missing managed inventory field"));
        }
        Ok(())
    }
}

impl Section<'_> {
    fn read_field<'de, A: MapAccess<'de>>(
        &self,
        map: &mut A,
        bit: u8,
    ) -> std::result::Result<(), A::Error> {
        let db = self.db;
        match (self.kind, bit) {
            (Kind::Manifest(1), 1) => map.next_value_seed(ObjectRows { db, compact: false }),
            (Kind::Manifest(_), 1) => map.next_value_seed(Section {
                db,
                kind: Kind::Objects,
            }),
            (Kind::Manifest(3), 2) => map.next_value_seed(Section {
                db,
                kind: Kind::Absences,
            }),
            (Kind::Manifest(_), 2) => map
                .next_value_seed(items(MAX_ENTRIES, |_, item: Absence| {
                    insert_absence(db, &item.authority, &item.reason)
                })),
            (Kind::Manifest(_), 4) => text_table(
                map,
                db,
                "INSERT INTO external(id,authority) VALUES (?1,?2)",
                MAX_ENTRIES,
            ),
            (Kind::Objects, 1) => {
                let mut insert = db
                    .query("INSERT INTO strings VALUES (?1,?2)")
                    .map_err(de::Error::custom)?;
                let mut previous = String::new();
                let mut bytes = 0;
                map.next_value_seed(items(
                    MAX_ENTRIES * 8,
                    |id, (prefix, suffix): (usize, String)| {
                        previous = expand(&previous, prefix, &suffix, &mut bytes)?;
                        insert.bind_integer(1, id)?;
                        insert.bind(2, &previous)?;
                        insert.run()
                    },
                ))
            }
            (Kind::Objects, 2) => {
                let mut insert = db
                    .query("INSERT INTO contents(id,digest,size) VALUES (?1,?2,?3)")
                    .map_err(de::Error::custom)?;
                map.next_value_seed(items(MAX_ENTRIES, |id, (digest, size): (i64, u64)| {
                    insert.bind_integer(1, id)?;
                    insert.bind_integer(2, digest)?;
                    insert.bind(3, &size.to_string())?;
                    insert.run()
                }))
            }
            (Kind::Objects, 4) => map.next_value_seed(ObjectRows { db, compact: true }),
            (Kind::Absences, 1) => {
                text_table(map, db, "INSERT INTO reasons VALUES (?1,?2)", MAX_ENTRIES)
            }
            (Kind::Absences, 2) => {
                let mut insert = db
                    .query("INSERT INTO compact_absences VALUES (?1,?2,?3)")
                    .map_err(de::Error::custom)?;
                let mut previous = String::new();
                let mut bytes = 0;
                map.next_value_seed(items(
                    MAX_ENTRIES,
                    |id, (reason, prefix, suffix): (i64, usize, String)| {
                        previous = expand(&previous, prefix, &suffix, &mut bytes)?;
                        insert.bind_integer(1, id)?;
                        insert.bind_integer(2, reason)?;
                        insert.bind(3, &previous)?;
                        insert.run()
                    },
                ))
            }
            _ => unreachable!("the map dispatch validates its fields"),
        }
    }
}

// A Swift descriptor can name many records that share the same physical path.
// Stage each reference as its own row, even inside a single input descriptor.
struct ObjectRows<'a> {
    db: &'a Database<'a>,
    compact: bool,
}

impl<'de> DeserializeSeed<'de> for ObjectRows<'_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, input: D) -> std::result::Result<(), D::Error> {
        input.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for ObjectRows<'_> {
    type Value = ();

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("the Swift snapshot object array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<(), A::Error> {
        let mut object = self
            .db
            .query("INSERT INTO object_input VALUES (?1,?2)")
            .map_err(de::Error::custom)?;
        let mut authority = self
            .db
            .query("INSERT INTO authority_input VALUES (?1,?2,?3)")
            .map_err(de::Error::custom)?;
        let mut id = 0;
        let mut item = ObjectEntry {
            id,
            authority: &mut authority,
            compact: self.compact,
        };
        while let Some(value) = seq.next_element_seed(&mut item)? {
            if id == MAX_ENTRIES as i64 {
                return Err(de::Error::custom("managed objects exceed their bound"));
            }
            object.bind_integer(1, id).map_err(de::Error::custom)?;
            object.bind(2, &value).map_err(de::Error::custom)?;
            object.run().map_err(de::Error::custom)?;
            id += 1;
            item.id = id;
        }
        Ok(())
    }
}

struct ObjectEntry<'a, 'db> {
    id: i64,
    authority: &'a mut Rows<'db>,
    compact: bool,
}

impl<'de> DeserializeSeed<'de> for &mut ObjectEntry<'_, '_> {
    type Value = String;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        input: D,
    ) -> std::result::Result<String, D::Error> {
        if self.compact {
            input.deserialize_seq(self)
        } else {
            input.deserialize_map(self)
        }
    }
}

impl<'de> Visitor<'de> for &mut ObjectEntry<'_, '_> {
    type Value = String;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a Swift managed object entry")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<String, A::Error> {
        let mut fields = [0_i64; 7];
        for field in &mut fields {
            *field = seq
                .next_element()?
                .ok_or_else(|| de::Error::custom("invalid compact object row"))?;
        }
        let mut ordinal = 0;
        while let Some(authority) = seq.next_element::<i64>()? {
            self.authority
                .bind_integer(1, self.id)
                .map_err(de::Error::custom)?;
            self.authority
                .bind_integer(2, ordinal)
                .map_err(de::Error::custom)?;
            self.authority
                .bind_integer(3, authority)
                .map_err(de::Error::custom)?;
            self.authority.run().map_err(de::Error::custom)?;
            ordinal += 1;
        }
        serde_json::to_string(&fields).map_err(de::Error::custom)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<String, A::Error> {
        let mut descriptor = None;
        let mut sha256 = None;
        let mut size = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "descriptor" if descriptor.is_none() => {
                    descriptor = Some(map.next_value_seed(PlainDescriptor(self))?)
                }
                "sha256" if sha256.is_none() => sha256 = Some(map.next_value()?),
                "size" if size.is_none() => size = Some(map.next_value()?),
                _ => return Err(de::Error::custom("unexpected Swift managed object field")),
            }
        }
        let object = Object {
            descriptor: descriptor.ok_or_else(|| de::Error::missing_field("descriptor"))?,
            sha256: sha256.ok_or_else(|| de::Error::missing_field("sha256"))?,
            size: size.ok_or_else(|| de::Error::missing_field("size"))?,
        };
        serde_json::to_string(&object).map_err(de::Error::custom)
    }
}

struct PlainDescriptor<'a, 'entry, 'db>(&'a mut ObjectEntry<'entry, 'db>);

impl<'de> DeserializeSeed<'de> for PlainDescriptor<'_, '_, '_> {
    type Value = Descriptor;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        input: D,
    ) -> std::result::Result<Descriptor, D::Error> {
        input.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for PlainDescriptor<'_, '_, '_> {
    type Value = Descriptor;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a Swift managed object descriptor")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Descriptor, A::Error> {
        let mut descriptor = Descriptor {
            relative_path: String::new(),
            kind: String::new(),
            expected_sha256: None,
            expected_size: None,
            executable: false,
            link_target: None,
        };
        let mut seen = 0_u8;
        while let Some(key) = map.next_key::<String>()? {
            let bit = match key.as_str() {
                "relativePath" => 1,
                "kind" => 2,
                "executable" => 4,
                "authorities" => 8,
                "expectedSHA256" => 16,
                "expectedSize" => 32,
                "linkTarget" => 64,
                _ => return Err(de::Error::custom("unknown managed object descriptor field")),
            };
            if seen & bit != 0 {
                return Err(de::Error::custom(
                    "duplicate managed object descriptor field",
                ));
            }
            seen |= bit;
            match bit {
                1 => descriptor.relative_path = map.next_value()?,
                2 => descriptor.kind = map.next_value()?,
                4 => descriptor.executable = map.next_value()?,
                8 => {
                    map.next_value_seed(items(MAX_EXPANDED_BYTES, |ordinal, authority: String| {
                        let insert = &mut self.0.authority;
                        insert.bind_integer(1, self.0.id)?;
                        insert.bind_integer(2, ordinal)?;
                        insert.bind(3, &authority)?;
                        insert.run()
                    }))?
                }
                16 => descriptor.expected_sha256 = map.next_value()?,
                32 => descriptor.expected_size = map.next_value()?,
                64 => descriptor.link_target = map.next_value()?,
                _ => unreachable!("descriptor keys are enumerated"),
            }
        }
        if seen & 15 != 15 {
            return Err(de::Error::custom("missing managed object descriptor field"));
        }
        Ok(descriptor)
    }
}

fn text_table<'de, A: MapAccess<'de>>(
    map: &mut A,
    db: &Database<'_>,
    sql: &str,
    max: usize,
) -> std::result::Result<(), A::Error> {
    let mut insert = db.query(sql).map_err(de::Error::custom)?;
    map.next_value_seed(items(max, |id, item: String| {
        insert.bind_integer(1, id)?;
        insert.bind(2, &item)?;
        insert.run()
    }))
}

struct Items<T, F> {
    max: usize,
    write: F,
    item: PhantomData<T>,
}

fn items<T, F: FnMut(i64, T) -> Result<()>>(max: usize, write: F) -> Items<T, F> {
    Items {
        max,
        write,
        item: PhantomData,
    }
}

impl<'de, T, F> DeserializeSeed<'de> for Items<T, F>
where
    T: Deserialize<'de>,
    F: FnMut(i64, T) -> Result<()>,
{
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, input: D) -> std::result::Result<(), D::Error> {
        input.deserialize_seq(self)
    }
}

impl<'de, T, F> Visitor<'de> for Items<T, F>
where
    T: Deserialize<'de>,
    F: FnMut(i64, T) -> Result<()>,
{
    type Value = ();

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a Swift inventory array")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> std::result::Result<(), A::Error> {
        let mut count = 0;
        while let Some(item) = seq.next_element::<T>()? {
            if count == self.max {
                return Err(de::Error::custom("managed inventory exceeds its bound"));
            }
            (self.write)(count as i64, item).map_err(de::Error::custom)?;
            count += 1;
        }
        Ok(())
    }
}

fn expand(previous: &str, prefix: usize, suffix: &str, total: &mut usize) -> Result<String> {
    let base = previous
        .get(..prefix)
        .ok_or_else(|| refusal("invalid compact UTF-8 prefix"))?;
    *total += base.len() + suffix.len();
    if *total > MAX_EXPANDED_BYTES {
        return Err(refusal("expanded compact table exceeds its bound"));
    }
    Ok(format!("{base}{suffix}"))
}

fn decode_objects(db: &Database<'_>) -> Result<()> {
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

fn insert_object(db: &Database<'_>, id: i64, object: &Object) -> Result<()> {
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

fn index_authorities(db: &Database<'_>, compact: bool) -> Result<()> {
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

fn insert_absence(db: &Database<'_>, authority: &str, reason: &str) -> Result<()> {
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
