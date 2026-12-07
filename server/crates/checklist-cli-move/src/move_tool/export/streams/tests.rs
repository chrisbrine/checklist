use super::*;
use std::{
    env,
    fs::{self, DirBuilder},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Result<Self> {
        let path = env::temp_dir()
            .canonicalize()?
            .join(format!("checklist-command-export-{}", Uuid::new_v4()));
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn inventory_keeps_absence_rows_above_the_materialized_object_limit() -> Result<()> {
    for format in 1..=3 {
        let fixture = Fixture::new()?;
        let root = Directory::open(&fixture.0)?;
        let file = root.create(c"inventory.sqlite")?;
        let db = Database::scratch(&file)?;
        let body = absence_fixture(format, 500_001, false);
        super::super::inventory::stage(&db, body.as_bytes(), format)?;
        let mut rows = db.query("SELECT count(*),min(authority),max(reason) FROM absences")?;
        let row = rows.next()?.expect("absence summary");
        assert_eq!(row.integer(0)?, 500_001);
        assert_eq!(row.text(1)?, "source_capture:fixture:item");
        assert_eq!(row.text(2)?, "captured_deleted");
    }
    Ok(())
}

#[test]
fn inventory_refuses_malformed_legacy_absence_rows() -> Result<()> {
    for format in 1..=3 {
        let fixture = Fixture::new()?;
        let root = Directory::open(&fixture.0)?;
        let file = root.create(c"inventory.sqlite")?;
        let db = Database::scratch(&file)?;
        let body = absence_fixture(format, 2, true);
        assert!(super::super::inventory::stage(&db, body.as_bytes(), format).is_err());
    }
    Ok(())
}

fn absence_fixture(format: u32, count: usize, malformed: bool) -> String {
    let objects = if format == 1 {
        "[]"
    } else {
        r#"{"strings":[],"contents":[],"entries":[]}"#
    };
    let plain = r#"{"authority":"source_capture:fixture:item","reason":"captured_deleted"}"#;
    let compact = r#"[0,0,"source_capture:fixture:item"]"#;
    let entry = if format == 3 { compact } else { plain };
    let valid = format!("{entry},").repeat(count - 1);
    let last = match (malformed, format) {
        (true, 3) => r#"[1,0,"source_capture:fixture:item"]"#,
        (true, _) => r#"{"authority":"source_capture:fixture:item","reason":null}"#,
        _ => entry,
    };
    let mut absences = format!("[{valid}{last}]");
    if format == 3 {
        absences = format!(r#"{{"reasons":["captured_deleted"],"entries":{absences}}}"#);
    }
    format!(r#"{{"objects":{objects},"unavailable":{absences},"externalReferences":[]}}"#)
}

#[test]
fn command_export_keeps_exact_row_ids_in_key_order() -> Result<()> {
    for (disposition, result, second_principal) in [
        ("retained", "{}", "fixture-a"),
        (
            "retained",
            r#"{"format":"checklist-store-snapshot","status":"complete"}"#,
            "fixture-a",
        ),
        ("redacted", r#"{"base64":"eA=="}"#, "fixture-z"),
        ("tombstoned", r#"{"pruned":true}"#, "fixture-a"),
    ] {
        let low_id = "00000000-0000-4000-8000-000000000001";
        let high_id = "00000000-0000-4000-8000-000000000002";
        let (first_id, second_id) = if second_principal == "fixture-a" {
            (low_id, high_id)
        } else {
            (high_id, low_id)
        };
        let fixture = Fixture::new()?;
        let directory = Directory::open(&fixture.0)?;
        let file = directory.create(c"fixture.sqlite")?;
        let db = Database::scratch(&file)?;
        insert_commands(
            &db,
            result,
            ("fixture-a", first_id),
            (second_principal, second_id),
        )?;
        let mut streams = command_streams(&db, &directory)?;
        assert_eq!(streams.len(), 1);
        let mut stream = streams
            .remove(disposition)
            .expect("expected command stream");
        stream
            .file
            .as_mut()
            .expect("two exported commands")
            .1
            .flush()?;
        let bytes = fs::read_to_string(fixture.0.join(format!("commands--{disposition}.ndjson")))?;
        let rows = bytes
            .lines()
            .map(serde_json::from_str)
            .collect::<serde_json::Result<Vec<Value>>>()?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["key"], json!(["fixture-a", first_id]));
        assert_eq!(rows[0]["source_ordinal"], "9007199254740993");
        assert_eq!(rows[1]["key"], json!([second_principal, second_id]));
        assert_eq!(rows[1]["source_ordinal"], "17");
    }
    Ok(())
}

fn insert_commands(
    db: &Database<'_>,
    result: &str,
    first_key: (&str, &str),
    second_key: (&str, &str),
) -> Result<()> {
    db.execute(
        c"CREATE TABLE commands (
        principal TEXT COLLATE checklist_storage_v2 NOT NULL,
        command_id TEXT COLLATE checklist_storage_v2 NOT NULL,
        digest TEXT NOT NULL, result TEXT NOT NULL, PRIMARY KEY (principal, command_id)
    )",
    )?;
    let mut insert = db.query(
        "INSERT INTO commands (rowid, principal, command_id, digest, result)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (row_id, (principal, command_id)) in [(17, second_key), (9_007_199_254_740_993, first_key)]
    {
        insert.bind_integer(1, row_id)?;
        insert.bind(2, principal)?;
        insert.bind(3, command_id)?;
        insert.bind(4, &"a".repeat(64))?;
        insert.bind(5, result)?;
        insert.run()?;
    }
    Ok(())
}
