//! Parent-transcript head/tail inspection and parent-child lineage matching (CL-839).

use crate::scan::{
    ChildCompaction, EventStamp, LineFields, LineRead, MAX_LINE_BYTES, is_non_bg_title,
    line_identity_ok, parse_distinct_uuid, parse_nonblank, read_bounded_line,
};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
};
use uuid::Uuid;

const HEAD_SCAN_LIMIT: u64 = 4 * 1024 * 1024;
const SMALL_TAIL: u64 = 4 * 1024 * 1024;
const LARGE_TAIL: u64 = 16 * 1024 * 1024;

pub(crate) struct ParentSummary {
    pub(crate) first: EventStamp,
    pub(crate) last: EventStamp,
    pub(crate) tail_stamps: BTreeMap<String, EventStamp>,
    pub(crate) tail_complete: bool,
    pub(crate) cwd: Option<String>,
    pub(crate) entrypoint: Option<String>,
    pub(crate) has_custom_title: bool,
}

/// Fast head check: returns `Some(parent_uuid)` only when the first `uuid`-bearing event
/// carries `forkedFrom.sessionId` for a distinct valid UUID and consistent `sessionId`.
pub(crate) fn probe_fork_parent(file: &mut File, expected_id: Uuid) -> io::Result<Option<Uuid>> {
    let expected = expected_id.to_string();
    let mut found = None;
    scan_head(file, &expected, |line| {
        if let Some(ff) = &line.forked_from {
            found = parse_distinct_uuid(&ff.session_id, expected_id);
            return HeadStep::Done;
        }
        if line.uuid.is_some() {
            HeadStep::Done
        } else {
            HeadStep::Next
        }
    })?;
    Ok(found)
}

/// Inspect `parent_id.jsonl` head and bounded tail without loading huge files into RAM.
pub(crate) fn inspect_parent(
    file: &mut File,
    parent_id: Uuid,
) -> io::Result<Option<ParentSummary>> {
    let (file_len, expected) = (file.metadata()?.len(), parent_id.to_string());
    let Some((first, cwd, entrypoint, titled)) = read_parent_head(file, &expected)? else {
        return Ok(None);
    };
    let tail_complete = file_len <= SMALL_TAIL;
    let Some((last, tail_stamps, tail_titled)) =
        read_bounded_parent_tail(file, &expected, file_len, tail_complete)?
    else {
        return Ok(None);
    };
    Ok(Some(ParentSummary {
        first,
        last,
        tail_stamps,
        tail_complete,
        cwd,
        entrypoint,
        has_custom_title: titled || tail_titled,
    }))
}

type ParentHead = (EventStamp, Option<String>, Option<String>, bool);

fn read_parent_head(file: &mut File, expected: &str) -> io::Result<Option<ParentHead>> {
    let (mut first, mut cwd, mut entrypoint, mut titled) = (None, None, None, false);
    if !scan_head(file, expected, |line| {
        titled |= is_non_bg_title(&line);
        cwd = cwd.take().or(line.cwd);
        entrypoint = entrypoint.take().or(line.entrypoint);
        if let Some(uuid) = line.uuid.filter(|u| !u.is_empty()) {
            first = Some(EventStamp {
                uuid,
                kind: line.kind,
            });
            return HeadStep::Done;
        }
        HeadStep::Next
    })? {
        return Ok(None);
    }
    Ok(first.map(|f| (f, cwd, entrypoint, titled)))
}

fn read_bounded_parent_tail(
    file: &mut File,
    expected: &str,
    file_len: u64,
    tail_complete: bool,
) -> io::Result<Option<ParentTail>> {
    if tail_complete {
        return read_parent_tail(file, expected, 0);
    }
    match read_parent_tail(file, expected, file_len.saturating_sub(SMALL_TAIL))? {
        Some(found) => Ok(Some(found)),
        None => read_parent_tail(file, expected, file_len.saturating_sub(LARGE_TAIL)),
    }
}

enum HeadStep {
    Next,
    Done,
}

fn scan_head(
    file: &mut File,
    expected: &str,
    mut on_line: impl FnMut(LineFields) -> HeadStep,
) -> io::Result<bool> {
    file.seek(SeekFrom::Start(0))?;
    let (mut reader, mut buf, mut read_total) = (BufReader::new(file), Vec::new(), 0u64);
    while read_total < HEAD_SCAN_LIMIT {
        let n = match read_bounded_line(&mut reader, &mut buf)? {
            LineRead::Eof => return Ok(true),
            LineRead::TooLong => return Ok(false),
            LineRead::Line(n) => n,
        };
        read_total += n as u64;
        let Some(parsed) = parse_nonblank(&buf) else {
            continue;
        };
        let Some(line) = parsed.filter(|l| line_identity_ok(l, expected)) else {
            return Ok(false);
        };
        if matches!(on_line(line), HeadStep::Done) {
            return Ok(true);
        }
    }
    Ok(true)
}

type ParentTail = (EventStamp, BTreeMap<String, EventStamp>, bool);

fn read_parent_tail(file: &mut File, expected: &str, start: u64) -> io::Result<Option<ParentTail>> {
    file.seek(SeekFrom::Start(start))?;
    let (mut reader, mut buf) = (BufReader::new(file), Vec::new());
    if start > 0 && !matches!(read_bounded_line(&mut reader, &mut buf)?, LineRead::Line(_)) {
        return Ok(None);
    }
    let (mut last, mut stamps, mut titled) = (None, BTreeMap::new(), false);
    loop {
        match read_bounded_line(&mut reader, &mut buf)? {
            LineRead::Eof => break,
            LineRead::TooLong => return Ok(None),
            LineRead::Line(_) => {}
        }
        if !record_parent_tail_line(&buf, expected, &mut last, &mut stamps, &mut titled) {
            return Ok(None);
        }
    }
    Ok(last.map(|end| (end, stamps, titled)))
}

fn record_parent_tail_line(
    buf: &[u8],
    expected: &str,
    last: &mut Option<EventStamp>,
    stamps: &mut BTreeMap<String, EventStamp>,
    titled: &mut bool,
) -> bool {
    let Some(parsed) = parse_nonblank(buf) else {
        return true;
    };
    let Some(line) = parsed.filter(|l| line_identity_ok(l, expected)) else {
        return false;
    };
    *titled |= is_non_bg_title(&line);
    if let Some(uuid) = line.uuid.filter(|u| !u.is_empty()) {
        let stamp = EventStamp {
            uuid: uuid.clone(),
            kind: line.kind,
        };
        stamps.insert(uuid, stamp.clone());
        *last = Some(stamp);
    }
    true
}

/// Cross-verify that `child` is a linear background-compaction continuation of `parent`.
pub(crate) fn matches_parent(child: &ChildCompaction, parent: &ParentSummary) -> bool {
    let same = |a: &EventStamp, b: &EventStamp| a.uuid == b.uuid && a.kind == b.kind;
    if !same(&child.first_fork, &parent.first) || !same(&child.last_fork, &parent.last) {
        return false;
    }
    if (parent.cwd.is_some() && child.cwd != parent.cwd)
        || (parent.entrypoint.is_some() && child.entrypoint != parent.entrypoint)
        || (parent.has_custom_title && child.restored_title.is_none())
    {
        return false;
    }
    let total = child.tail_forks.len();
    let required = if parent.tail_complete {
        total
    } else {
        total.min(parent.tail_stamps.len())
    };
    let must_exist_from = total.saturating_sub(required);
    child.tail_forks.iter().enumerate().all(|(idx, sample)| {
        match parent.tail_stamps.get(&sample.uuid) {
            Some(found) => same(found, sample),
            None => idx < must_exist_from,
        }
    })
}

/// Read exact slice at `(offset, len)` for O(1) cache revalidation.
pub(crate) fn read_exact_slice(file: &mut File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    if len == 0 || len > MAX_LINE_BYTES {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut out = vec![0u8; len];
    file.read_exact(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod host_tests {
    use crate::resolve_root;
    use std::{fs::File, path::PathBuf};
    use uuid::Uuid;

    const HOST_CASES: &[(&str, &str, &str)] = &[
        (
            "-workspaces-checklist",
            "94fdb82e-e5fb-4d2c-9367-5ee394cf0c92",
            "4ac20f21-26c2-40ad-bcce-1173e7f6b368",
        ),
        (
            "-workspaces-checklist",
            "6fc50563-4a72-4aff-a258-91f1ce45db1a",
            "4ac20f21-26c2-40ad-bcce-1173e7f6b368",
        ),
        (
            "-workspaces-checklist",
            "0580cc24-8668-4b6c-b5f6-a2256a0101e4",
            "4ac20f21-26c2-40ad-bcce-1173e7f6b368",
        ),
        (
            "-workspaces-checklist",
            "b98ad2e7-5c60-4b70-8daa-f1e973691cf0",
            "a0a9db03-28c5-4f14-ac4f-8beff192f2f3",
        ),
        (
            "-workspaces-checklist",
            "946d45c2-9cb1-4dce-a04d-baeab44e4689",
            "a0a9db03-28c5-4f14-ac4f-8beff192f2f3",
        ),
        (
            "-workspaces-checklist",
            "b1a91838-04fa-44ac-8a9b-0061c68ad2e1",
            "d1f5c494-2ebd-4a20-851b-ecce49b85de2",
        ),
        (
            "-workspaces-darklord",
            "900f87c0-e2f7-4d89-934a-2eb38a3242b6",
            "9f690a9b-d5a9-4086-8f8e-7ef767970fb8",
        ),
        (
            "-workspaces-darklord",
            "54312c8d-7941-42db-b56e-b0cd28c04d64",
            "308a5b63-60e6-4d6b-ba15-afb96cdce380",
        ),
        (
            "-workspaces-darklord",
            "d6e47ef7-2fd9-46dd-98af-78f214bfc20f",
            "56014814-22c4-43f7-b606-82393420169f",
        ),
        (
            "-workspaces-darklord",
            "f99285cf-2c9d-49a3-a856-9ced2374cc0f",
            "56014814-22c4-43f7-b606-82393420169f",
        ),
    ];

    #[test]
    fn real_host_named_compaction_cases_resolve_when_enabled() {
        if std::env::var_os("CHECKLIST_VERIFY_HOST_TRANSCRIPTS").is_none() {
            return;
        }
        let home = std::env::var("HOME").expect("HOME set");
        let open = |path: &std::path::Path| File::open(path).ok();
        for (sub, leaf, root) in HOST_CASES {
            let dir = PathBuf::from(&home).join(".claude/projects").join(sub);
            let (leaf_id, root_id) = (
                Uuid::parse_str(leaf).unwrap(),
                Uuid::parse_str(root).unwrap(),
            );
            assert_eq!(resolve_root(&open, &dir, leaf_id), root_id, "first {leaf}");
            assert_eq!(resolve_root(&open, &dir, leaf_id), root_id, "cached {leaf}");
        }
    }
}
