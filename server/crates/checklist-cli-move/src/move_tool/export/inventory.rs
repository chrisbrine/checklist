mod decode;
mod object_input;

use super::{Result, refusal, sqlite::Database};
use decode::{decode_objects, index_authorities, insert_absence, insert_object};
use object_input::ObjectRows;
use serde::{
    Deserialize, Serialize,
    de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use std::{fmt, io::Read, marker::PhantomData};

const MAX_ENTRIES: usize = 500_000;
const MAX_EXPANDED_BYTES: usize = 512 * 1024 * 1024;
// Swift's 1 GiB working budget charges at least 96 bytes per absence,
// independently of its limit on the number of materialized objects.
const MAX_ABSENCES: usize = 1024 * 1024 * 1024 / 96;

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
        CREATE TABLE missing_paths (path TEXT PRIMARY KEY, target TEXT NOT NULL) WITHOUT ROWID;
        CREATE TABLE inventory (identity TEXT PRIMARY KEY, body TEXT NOT NULL) WITHOUT ROWID;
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
                .next_value_seed(items(MAX_ABSENCES, |_, item: Absence| {
                    insert_absence(db, &item.authority, &item.reason)
                })),
            (Kind::Manifest(_), 4) => text_table(
                map,
                db,
                "INSERT INTO external(id,authority) VALUES (?1,?2)",
                MAX_ENTRIES,
            ),
            (Kind::Objects, 1) => read_strings(map, db),
            (Kind::Objects, 2) => read_contents(map, db),
            (Kind::Objects, 4) => map.next_value_seed(ObjectRows { db, compact: true }),
            (Kind::Absences, 1) => {
                text_table(map, db, "INSERT INTO reasons VALUES (?1,?2)", MAX_ENTRIES)
            }
            (Kind::Absences, 2) => read_compact_absences(map, db),
            _ => unreachable!("the map dispatch validates its fields"),
        }
    }
}

fn read_strings<'de, A: MapAccess<'de>>(
    map: &mut A,
    db: &Database<'_>,
) -> std::result::Result<(), A::Error> {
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

fn read_contents<'de, A: MapAccess<'de>>(
    map: &mut A,
    db: &Database<'_>,
) -> std::result::Result<(), A::Error> {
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

fn read_compact_absences<'de, A: MapAccess<'de>>(
    map: &mut A,
    db: &Database<'_>,
) -> std::result::Result<(), A::Error> {
    let mut insert = db
        .query("INSERT INTO compact_absences VALUES (?1,?2,?3)")
        .map_err(de::Error::custom)?;
    let mut previous = String::new();
    let mut bytes = 0;
    map.next_value_seed(items(
        MAX_ABSENCES,
        |id, (reason, prefix, suffix): (i64, usize, String)| {
            previous = expand(&previous, prefix, &suffix, &mut bytes)?;
            insert.bind_integer(1, id)?;
            insert.bind_integer(2, reason)?;
            insert.bind(3, &previous)?;
            insert.run()
        },
    ))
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
