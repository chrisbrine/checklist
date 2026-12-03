use super::super::{Result, refusal, sqlite::Database};
use std::collections::BTreeMap;

pub(super) fn verify_schema(db: &Database<'_>) -> Result<()> {
    let mut expected = BTreeMap::from([
        ("commands", ("table", "commands")),
        ("cursors", ("table", "cursors")),
        ("events", ("table", "events")),
        ("metadata", ("table", "metadata")),
        ("records", ("table", "records")),
        ("sqlite_sequence", ("table", "sqlite_sequence")),
        ("sqlite_autoindex_commands_1", ("index", "commands")),
        ("sqlite_autoindex_cursors_1", ("index", "cursors")),
        ("sqlite_autoindex_events_1", ("index", "events")),
        ("sqlite_autoindex_metadata_1", ("index", "metadata")),
        ("sqlite_autoindex_records_1", ("index", "records")),
        ("events_scope", ("index", "events")),
        ("records_scope", ("index", "records")),
        ("records_delivery_message", ("index", "records")),
        (
            "records_delivery_recipient_generation",
            ("index", "records"),
        ),
    ]);
    let mut rows = db.query("SELECT name,type,tbl_name FROM sqlite_schema")?;
    while let Some(row) = rows.next()? {
        if expected.remove(row.text(0)?) != Some((row.text(1)?, row.text(2)?)) {
            return Err(refusal("unexpected object in captured SQLite schema"));
        }
    }
    if !expected.is_empty() {
        return Err(refusal("captured SQLite schema is incomplete"));
    }
    verify_record_layout(db)
}

fn verify_record_layout(db: &Database<'_>) -> Result<()> {
    // These layout checks establish the rowid and primary-index invariants
    // used by the streaming record walk.
    let mut layout = db.query("PRAGMA main.table_list('records')")?;
    let table = layout
        .next()?
        .ok_or_else(|| refusal("missing records table layout"))?;
    if table.integer(3)? != 5 || table.integer(4)? != 0 || table.integer(5)? != 0 {
        return Err(refusal("unsupported records table layout"));
    }
    let mut columns = db.query("PRAGMA main.table_xinfo('records')")?;
    for (name, kind, primary) in [
        ("id", "TEXT", 1),
        ("project_id", "TEXT", 0),
        ("type", "TEXT", 0),
        ("revision", "INTEGER", 0),
        ("data", "TEXT", 0),
    ] {
        let column = columns
            .next()?
            .ok_or_else(|| refusal("missing records table column"))?;
        if column.text(1)? != name
            || column.text(2)? != kind
            || column.integer(5)? != primary
            || column.integer(6)? != 0
        {
            return Err(refusal("unsupported records table column"));
        }
    }
    let mut index = db.query("PRAGMA main.index_xinfo('sqlite_autoindex_records_1')")?;
    let key = index
        .next()?
        .ok_or_else(|| refusal("missing records primary index"))?;
    if key.text(2)? != "id" || key.integer(3)? != 0 || key.text(4)? != "checklist_storage_v2" {
        return Err(refusal("unsupported records primary index"));
    }
    Ok(())
}
