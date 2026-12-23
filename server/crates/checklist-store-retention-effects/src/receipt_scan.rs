//! Which finished commands hold an answer that names one of a set of keys.
//!
//! The first read covers every stored answer of a project, so it runs in bounded units before the
//! corpus fence and may stop and go on in a later snapshot. A change that a unit could not see was
//! written by a transaction at or above the oldest one open at the first snapshot (`write_xid`,
//! CL-682). [`ReceiptScan::caught_up`] rereads only those commands, so its caller can hold the fence.
//! A scan lives in memory. After a restart, [`ReceiptScan::cover`] starts a new one.

use checklist_store_core::Error;
use sqlx::PgConnection;
use std::collections::{BTreeSet, VecDeque};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Payload bytes per statement, far below the statement timeout. A page has 2,500 commands.
const BODY_BYTES: i64 = 16 * 1024 * 1024;
/// More keys than this make the pattern slower than the documents it spares.
const PATTERN_KEYS: usize = 256;

#[derive(Clone, Debug)]
pub struct ReceiptScan {
    slice: Duration,
    fresh: Duration,
    project: String,
    keys: BTreeSet<String>,
    pattern: Option<String>,
    /// The oldest transaction that a unit may not have seen, once the scan has started.
    horizon: Option<String>,
    /// When this scan last read something. Each unit counts, so a slow first read never gets old.
    read_at: Instant,
    after: (String, String),
    walked: bool,
    bodies: VecDeque<Body>,
    named: BTreeSet<(String, String)>,
}

#[derive(Clone, Debug)]
struct Body {
    principal: String,
    command: String,
    payload: Uuid,
    bytes: i64,
}

#[derive(sqlx::FromRow)]
struct PageRow {
    principal: String,
    command_id: String,
    named: bool,
    payload_id: Option<Uuid>,
    bytes: Option<i64>,
    more: bool,
}

impl ReceiptScan {
    /// A scan of nothing. `slice` bounds the time that one call spends on the first read. A finished
    /// scan that then waited longer than `fresh` starts again, because its reread grows with every
    /// command that was written meanwhile.
    pub fn new(slice: Duration, fresh: Duration) -> Self {
        Self {
            slice,
            fresh,
            project: String::new(),
            keys: BTreeSet::new(),
            pattern: None,
            horizon: None,
            read_at: Instant::now(),
            after: Default::default(),
            walked: true,
            bodies: VecDeque::new(),
            named: BTreeSet::new(),
        }
    }

    fn finished(&self) -> bool {
        self.walked && self.bodies.is_empty()
    }

    /// Whether this scan looks for every one of `keys` in `project`.
    pub fn covers<'a>(&self, project: &str, keys: impl IntoIterator<Item = &'a str>) -> bool {
        self.project == project && keys.into_iter().all(|key| self.keys.contains(key))
    }

    /// The commands found so far, as principals and command IDs.
    pub fn named(&self) -> (Vec<&str>, Vec<&str>) {
        self.named
            .iter()
            .map(|(principal, command)| (principal.as_str(), command.as_str()))
            .unzip()
    }

    /// Go on with an unfinished first read for one slice. True when none remains.
    pub async fn resume(&mut self, db: &mut PgConnection) -> Result<bool, Error> {
        let end = Instant::now() + self.slice;
        read_until(self, db, end).await?;
        Ok(self.finished())
    }

    async fn read_unit(&mut self, db: &mut PgConnection) -> Result<(), Error> {
        if self.horizon.is_none() {
            self.horizon = Some(oldest_open(db).await?);
        }
        if self.bodies.is_empty() {
            self.read_page(db).await?;
        } else {
            self.read_bodies(db).await?;
        }
        self.read_at = Instant::now();
        Ok(())
    }

    /// Find the commands that name one of `keys` at the caller's snapshot. False when the first
    /// read needs another slice. Other keys or an old scan start a new read.
    pub async fn cover(
        &mut self,
        db: &mut PgConnection,
        project: &str,
        keys: &[&str],
    ) -> Result<bool, Error> {
        let old = self.finished() && self.read_at.elapsed() > self.fresh;
        if old || !self.covers(project, keys.iter().copied()) {
            let keys: BTreeSet<String> = keys.iter().map(|key| (*key).to_owned()).collect();
            *self = Self {
                project: project.to_owned(),
                pattern: pattern(&keys),
                keys,
                walked: false,
                ..Self::new(self.slice, self.fresh)
            };
        }
        let finished = self.resume(db).await?;
        if finished {
            *self = self.caught_up(db).await?;
        }
        Ok(finished)
    }

    /// This finished scan with every later change read at the caller's snapshot.
    pub async fn caught_up(&self, db: &mut PgConnection) -> Result<Self, Error> {
        let horizon = self
            .horizon
            .as_ref()
            .filter(|_| self.finished())
            .ok_or(Error::Conflict)?;
        // First the new horizon, then the read: a later transaction is read again next time.
        let next = oldest_open(&mut *db).await?;
        let changed: Vec<(String, String)> =
            sqlx::query_as(include_str!("receipt_scan/changed.sql"))
                .bind(&self.project)
                .bind(self.key_list())
                .bind(horizon)
                .fetch_all(db)
                .await?;
        let mut scan = self.clone();
        scan.horizon = Some(next);
        scan.read_at = Instant::now();
        scan.named.extend(changed);
        Ok(scan)
    }

    fn key_list(&self) -> Vec<&str> {
        self.keys.iter().map(String::as_str).collect()
    }

    async fn read_page(&mut self, db: &mut PgConnection) -> Result<(), Error> {
        let rows: Vec<PageRow> = sqlx::query_as(include_str!("receipt_scan/page.sql"))
            .bind(&self.project)
            .bind(&self.after.0)
            .bind(&self.after.1)
            .bind(self.key_list())
            .fetch_all(db)
            .await?;
        self.walked = rows.last().is_none_or(|last| !last.more);
        if let Some(last) = rows.last() {
            self.after = (last.principal.clone(), last.command_id.clone());
        }
        rows.into_iter().for_each(|row| self.sort(row));
        Ok(())
    }

    fn sort(&mut self, row: PageRow) {
        if row.named {
            self.named.insert((row.principal, row.command_id));
        } else if let Some(payload) = row.payload_id {
            self.bodies.push_back(Body {
                principal: row.principal,
                command: row.command_id,
                payload,
                bytes: row.bytes.unwrap_or_default(),
            });
        }
    }

    /// Read the next payloads of at most `BODY_BYTES`, or one larger payload.
    async fn read_bodies(&mut self, db: &mut PgConnection) -> Result<(), Error> {
        let mut bytes = 0;
        let count = self
            .bodies
            .iter()
            .take_while(|body| {
                bytes += body.bytes;
                bytes <= BODY_BYTES
            })
            .count()
            .max(1);
        let batch = || self.bodies.iter().take(count);
        let named: Vec<(String, String)> = sqlx::query_as(include_str!("receipt_scan/bodies.sql"))
            .bind(
                batch()
                    .map(|body| body.principal.as_str())
                    .collect::<Vec<_>>(),
            )
            .bind(
                batch()
                    .map(|body| body.command.as_str())
                    .collect::<Vec<_>>(),
            )
            .bind(batch().map(|body| body.payload).collect::<Vec<_>>())
            .bind(self.key_list())
            .bind(&self.pattern)
            .fetch_all(db)
            .await?;
        self.bodies.drain(..count);
        self.named.extend(named);
        Ok(())
    }
}

/// Read at least one unit, then go on until `end` or the last unit.
async fn read_until(
    scan: &mut ReceiptScan,
    db: &mut PgConnection,
    end: Instant,
) -> Result<(), Error> {
    while !scan.finished() {
        scan.read_unit(db).await?;
        if Instant::now() >= end {
            break;
        }
    }
    Ok(())
}

async fn oldest_open(db: &mut PgConnection) -> Result<String, Error> {
    Ok(
        sqlx::query_scalar("SELECT pg_snapshot_xmin(pg_current_snapshot())::text")
            .fetch_one(db)
            .await?,
    )
}

/// A pattern that matches the escaped bytes of every JSON text that names one of `keys`. JSON may
/// also write a printable ASCII character as `\u00XX`, so such an escape matches too. `None` when a
/// key has a character that JSON or `encode` can write in another way.
fn pattern(keys: &BTreeSet<String>) -> Option<String> {
    let plain = |key: &String| {
        !key.is_empty()
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
    };
    if keys.is_empty() || keys.len() > PATTERN_KEYS || !keys.iter().all(plain) {
        return None;
    }
    let names: Vec<&str> = keys.iter().map(String::as_str).collect();
    Some(format!(r"{}|\\\\u00[2-7]", names.join("|")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn only_plain_keys_make_a_pattern() {
        assert_eq!(
            pattern(&keys(&["b-2", "a_1"])).as_deref(),
            Some(r"a_1|b-2|\\\\u00[2-7]")
        );
        for key in ["", "a.b", "a/b", "a\"b", "a b", "é", "a+"] {
            assert_eq!(pattern(&keys(&["plain", key])), None, "{key:?}");
        }
        assert_eq!(pattern(&keys(&[])), None);
        let many: BTreeSet<String> = (0..=PATTERN_KEYS).map(|n| format!("k{n}")).collect();
        assert_eq!(pattern(&many), None);
    }

    #[test]
    fn a_new_scan_covers_nothing() {
        let scan = ReceiptScan::new(Duration::ZERO, Duration::ZERO);
        assert!(!scan.covers("", ["one"]));
        assert!(!scan.covers("project", []));
        assert!(scan.finished() && scan.horizon.is_none());
        assert_eq!(scan.named(), (vec![], vec![]));
    }
}
