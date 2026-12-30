//! Read-only replay of the qualification tools' recovery journals. Never repair
//! records here. A failed inspection leaves the updater's retirement queued.
mod record;

use super::{Inventory, nonce};
use anyhow::{Context, Result, bail, ensure};
use record::Intent;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::{Metadata, OpenOptions},
    io::{BufRead, BufReader, ErrorKind},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::UNIX_EPOCH,
};

#[derive(PartialEq)]
enum Outcome {
    Pending,
    Moved,
    Retained,
    Unverified,
}

#[derive(Default)]
struct Journal {
    index: HashMap<String, usize>,
    records: Vec<(Intent, Outcome)>,
}

impl Journal {
    fn append(&mut self, row: Value, scratch: bool) -> Result<()> {
        let (version, key, first) = if scratch {
            (2, "nonce", "written")
        } else {
            (1, "id", "intent")
        };
        ensure!(
            row["version"] == version,
            "unknown recovery journal version"
        );
        let id = row[key]
            .as_str()
            .filter(|s| nonce(s))
            .context("invalid recovery ID")?;
        let state = row["state"].as_str().context("missing recovery state")?;
        if !scratch && let Some(ms) = row.get("final_gate_ms") {
            ensure!(
                ms.as_f64().is_some_and(|n| n >= 0.0),
                "invalid Trash timing"
            );
        }
        if state == first {
            ensure!(!self.index.contains_key(id), "duplicate recovery intent");
            let intent = Intent::parse(&row, scratch)?;
            self.index.insert(id.to_owned(), self.records.len());
            self.records.push((intent, Outcome::Pending));
            return Ok(());
        }
        let i = self.index.get(id).context("outcome without intent")?;
        let (intent, result) = &mut self.records[*i];
        ensure!(
            scratch || *result == Outcome::Pending,
            "duplicate Trash outcome"
        );
        *result = outcome(scratch, state, &row, intent)?;
        Ok(())
    }

    fn pending(self) -> Vec<Intent> {
        // A later confirmed move settles older *unanswered* standalone intents
        // for the same source, but never supersedes an unverified outcome.
        let mut moved = Vec::new();
        let mut pending = Vec::new();
        for (intent, result) in self.records.into_iter().rev() {
            match result {
                Outcome::Moved => moved.push(intent.source),
                Outcome::Retained => (),
                Outcome::Pending if moved.contains(&intent.source) => (),
                _ => pending.push(intent),
            }
        }
        pending
    }
}

fn outcome(scratch: bool, state: &str, row: &Value, intent: &Intent) -> Result<Outcome> {
    Ok(match (scratch, state) {
        (true, "finished" | "restored" | "unused") => Outcome::Retained,
        (false, "moved") => {
            intent.verify_move(row)?;
            Outcome::Moved
        }
        (false, "retained") => {
            ensure!(
                row.get("reason").is_none_or(Value::is_string),
                "invalid retained reason"
            );
            Outcome::Retained
        }
        (false, "unverified") => {
            record::unverified(row)?;
            Outcome::Unverified
        }
        _ => bail!("invalid recovery outcome"),
    })
}

fn stamp(meta: &Metadata) -> (u64, u64, u64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.size(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

fn read(path: &Path, scratch: bool) -> Result<Vec<Intent>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let file = match file {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    file.try_lock_shared()?;
    let meta = file.metadata()?;
    // SAFETY: getuid has no parameters or memory preconditions.
    let uid = unsafe { libc::getuid() };
    ensure!(
        meta.is_file() && meta.uid() == uid && meta.nlink() == 1,
        "unsafe recovery journal"
    );
    let journal = parse(&file, scratch)?;
    ensure!(
        stamp(&meta) == stamp(&path.symlink_metadata()?),
        "recovery journal changed"
    );
    Ok(journal.pending())
}

fn parse(file: &std::fs::File, scratch: bool) -> Result<Journal> {
    let mut journal = Journal::default();
    let mut input = BufReader::new(file);
    let mut line = String::new();
    while input.read_line(&mut line)? > 0 {
        ensure!(!scratch || line.ends_with('\n'), "partial scratch append");
        if !line.trim().is_empty() {
            journal.append(serde_json::from_str(&line)?, scratch)?;
        }
        line.clear();
    }
    ensure!(
        !scratch || !journal.records.is_empty(),
        "empty scratch journal"
    );
    Ok(journal)
}

fn birth(meta: &Metadata) -> Result<f64> {
    let seconds = meta.created()?.duration_since(UNIX_EPOCH)?.as_secs_f64();
    ensure!(seconds > 0.0, "unavailable birth time");
    Ok(seconds)
}

fn restored(path: &Path, meta: &Metadata, intent: &Intent) -> Result<bool> {
    if path.file_name() != Path::new(&intent.source.path).file_name()
        || (!meta.is_dir() && meta.nlink() != 1)
    {
        return Ok(false);
    }
    let parent = path
        .parent()
        .context("missing recovery parent")?
        .symlink_metadata()?;
    let id = (parent.dev(), parent.ino(), birth(&parent)?);
    if !parent.is_dir() || Some(id) != intent.source.parent {
        return Ok(false);
    }
    if let Some(stage) = &intent.stage {
        let sibling = path.with_file_name(stage.file_name().context("missing stage name")?);
        return Ok(matches!(sibling.symlink_metadata(), Err(e) if e.kind()==ErrorKind::NotFound));
    }
    Ok(true)
}

fn inspect(path: &Path, meta: &Metadata, pending: &[Intent]) -> Result<()> {
    for intent in pending {
        let (dev, ino, kind, recorded) = intent.source.identity;
        if (
            meta.dev(),
            meta.ino(),
            meta.mode() & u32::from(libc::S_IFMT),
        ) != (dev, ino, kind)
        {
            continue;
        }
        let recorded = recorded.context("unknown recovery birth")?;
        if birth(meta)? == recorded {
            ensure!(restored(path, meta, intent)?, "unresolved recovery intent");
        }
    }
    Ok(())
}

fn inspect_journals(dir: &Path, work: &Path, entries: &Inventory) -> Result<()> {
    let mut pending = read(&dir.join(".checklist-trash-moves.jsonl"), false)?;
    pending.extend(read(&dir.join(".checklist-scratch-stages.jsonl"), true)?);
    if pending.is_empty() {
        return Ok(());
    }
    for (path, stamp) in entries {
        let meta = path.symlink_metadata()?;
        ensure!(
            (meta.dev(), meta.ino()) == (stamp.0, stamp.1),
            "recovery target changed"
        );
        inspect(path, &meta, &pending)?;
    }
    for path in work.ancestors().skip(1) {
        inspect(path, &path.symlink_metadata()?, &pending)?;
    }
    Ok(())
}

pub(super) fn check(work: &Path, entries: &Inventory) -> Result<()> {
    let home = dirs::home_dir().context("missing recovery home")?;
    inspect_journals(
        &home.join("Library/Caches/ChecklistQualification"),
        work,
        entries,
    )?;
    #[cfg(test)]
    inspect_journals(&work.with_file_name("recovery-fixtures"), work, entries)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn intent(id: &str) -> Value {
        json!({"version":1,"state":"intent","route":"bundle","id":id,
            "source":"/original","identity":[1,2,16384,9.25],"source_parent":[1,3,4.5]})
    }

    #[test]
    fn later_move_settles_only_unanswered_intents_for_the_same_identity() {
        let first = "a".repeat(32);
        let second = "b".repeat(32);
        let third = "c".repeat(32);
        let mut journal = Journal::default();
        journal.append(intent(&first), false).unwrap();
        journal.append(intent(&second), false).unwrap();
        journal
            .append(
                json!({"version":1,"id":second,"state":"unverified",
            "destination":"/trash","reason":"inconclusive"}),
                false,
            )
            .unwrap();
        journal.append(intent(&third), false).unwrap();
        journal
            .append(
                json!({"version":1,"id":third,"state":"moved","destination":"/trash",
            "destination_parent":null,"logical_bytes":123}),
                false,
            )
            .unwrap();
        let mut changed = intent(&"d".repeat(32));
        changed["identity"][3] = json!(10.0);
        journal.append(changed, false).unwrap();
        let pending = journal.pending();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].source.identity.3, Some(10.0));
        assert_eq!(pending[1].source.identity.3, Some(9.25));
    }

    #[test]
    fn corrupt_or_ambiguous_history_is_not_clearance() {
        let id = "a".repeat(32);
        let mut row = intent(&id);
        let mut journal = Journal::default();
        assert!(
            journal
                .append(json!({"version":2,"state":"unused","nonce":id}), true)
                .is_err()
        );
        row["destination"] = json!("/target");
        row["destination_parent"] = Value::Null;
        journal.append(row.clone(), false).unwrap();
        assert!(journal.append(row, false).is_err());
        assert!(
            journal
                .append(
                    json!({"version":1,"id":id,"state":"moved","destination":"/different",
            "destination_parent":null,"logical_bytes":4}),
                    false
                )
                .is_err()
        );
    }
}
