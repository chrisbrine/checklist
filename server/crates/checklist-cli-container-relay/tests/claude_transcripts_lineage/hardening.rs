//! Fail-closed parsing, sibling I/O error, and large-parent tail hardening tests (CL-839 f-2/a-2).

use crate::support::{
    CompactSpec, DirFixture, LocalAccess, compacted_lines, prove, root_lines, simple_compacted,
};
use checklist_cli_container_relay::{
    ConversationTarget,
    claude_transcripts::{Seen, TranscriptAccess, session},
};
use serde_json::json;
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use uuid::Uuid;

#[derive(Clone, Copy)]
enum SiblingFault {
    OpenDenied,
    WriteOnlyFd,
}

struct SiblingErrorAccess {
    failing_name: String,
    fault: SiblingFault,
    opens: AtomicUsize,
}

impl TranscriptAccess for SiblingErrorAccess {
    type Directory = PathBuf;

    fn subagents(&self, project: &Path, name: &OsStr) -> io::Result<Option<Self::Directory>> {
        LocalAccess.subagents(project, name)
    }

    fn open(&self, path: &Path) -> Option<File> {
        if path.file_name().and_then(OsStr::to_str) == Some(self.failing_name.as_str()) {
            self.opens.fetch_add(1, Ordering::SeqCst);
            return match self.fault {
                SiblingFault::OpenDenied => None,
                // Regular file with O_WRONLY passes metadata().is_file() then yields EBADF on read().
                SiblingFault::WriteOnlyFd => OpenOptions::new().write(true).open(path).ok(),
            };
        }
        LocalAccess.open(path)
    }
}

fn append_raw(path: &Path, bytes: &[u8], fx: &DirFixture, age_secs: u64) {
    let mut file = OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(bytes).unwrap();
    file.set_modified(fx.now - Duration::from_secs(age_secs))
        .unwrap();
}

fn seed_parent_pair(tag: &str) -> (DirFixture, Uuid, Uuid, PathBuf) {
    let fx = DirFixture::new(tag);
    let (old, child) = (Uuid::new_v4(), Uuid::new_v4());
    let old_path = fx.write(
        &format!("{old}.jsonl"),
        &root_lines(old, "o1", "o2", None, "Parent"),
        120,
    );
    (fx, old, child, old_path)
}

#[test]
fn oversized_parent_tail_line_fails_closed() {
    let (fx, old, child, old_path) = seed_parent_pair("huge-parent");
    let pad = "x".repeat(16 * 1024 * 1024 + 64);
    let huge = format!(
        "{{\"type\":\"user\",\"uuid\":\"o3-huge\",\"sessionId\":\"{old}\",\"payload\":\"{pad}\"}}\n"
    );
    append_raw(&old_path, huge.as_bytes(), &fx, 110);
    fx.write(
        &format!("{child}.jsonl"),
        &simple_compacted(child, old, "Parent", Some("toolu_huge_parent")),
        5,
    );
    assert_eq!(
        prove(&fx.dir, "toolu_huge_parent", fx.now),
        Ok(ConversationTarget::root(child))
    );
}

#[test]
fn oversized_child_line_fails_closed() {
    let (fx, old, child, _) = seed_parent_pair("huge-child");
    let child_lines = simple_compacted(child, old, "Parent", Some("toolu_huge_child"));
    let pad = "y".repeat(16 * 1024 * 1024 + 64);
    let huge = format!(
        "{{\"type\":\"user\",\"uuid\":\"unforked-huge\",\"sessionId\":\"{child}\",\"payload\":\"{pad}\"}}\n"
    );
    let child_path = fx.dir.join(format!("{child}.jsonl"));
    let mut body = format!("{}\n{huge}", child_lines[0]);
    for line in &child_lines[1..] {
        body.push_str(&line.to_string());
        body.push('\n');
    }
    fs::write(&child_path, body).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&child_path)
        .unwrap()
        .set_modified(fx.now - Duration::from_secs(5))
        .unwrap();

    assert_eq!(
        prove(&fx.dir, "toolu_huge_child", fx.now),
        Ok(ConversationTarget::root(child))
    );
}

#[test]
fn corrupt_non_blank_parent_tail_fails_closed_while_blank_lines_pass() {
    let (fx, old, child, old_path) = seed_parent_pair("corrupt-parent");
    append_raw(&old_path, b"\n   \n", &fx, 115);
    fx.write(
        &format!("{child}.jsonl"),
        &simple_compacted(child, old, "Parent", Some("toolu_blank_ok")),
        5,
    );
    assert_eq!(
        prove(&fx.dir, "toolu_blank_ok", fx.now),
        Ok(ConversationTarget::root(old))
    );
    append_raw(
        &old_path,
        b"{\"type\":\"user\",\"uuid\":\"d3-truncated\n",
        &fx,
        110,
    );
    assert_eq!(
        prove(&fx.dir, "toolu_blank_ok", fx.now),
        Ok(ConversationTarget::root(child))
    );
}

#[test]
fn sibling_io_errors_in_probe_and_inspect_fail_closed() {
    let (fx, old, child, _) = seed_parent_pair("sibling-io");
    let sib = Uuid::new_v4();
    fx.write(
        &format!("{child}.jsonl"),
        &simple_compacted(child, old, "Parent", Some("toolu_sib_io")),
        5,
    );
    let abandoned_sib = compacted_lines(CompactSpec {
        child: sib,
        parent: old,
        parent_first: "o1",
        parent_last: "earlier-u",
        restored_title: None,
        splice_last_after_compact: false,
        new_tool_id: None,
    });
    fx.write(&format!("{sib}.jsonl"), &abandoned_sib, 7200);

    for fault in [SiblingFault::OpenDenied, SiblingFault::WriteOnlyFd] {
        let access = SiblingErrorAccess {
            failing_name: format!("{sib}.jsonl"),
            fault,
            opens: AtomicUsize::new(0),
        };
        assert_eq!(
            session(
                &access,
                &fx.dir,
                "toolu_sib_io",
                fx.now,
                &mut Seen::default()
            ),
            Ok(ConversationTarget::root(child))
        );
        assert_eq!(access.opens.load(Ordering::SeqCst), 1);
    }
}

fn write_large_parent(fx: &DirFixture, old: Uuid) {
    let sid = old.to_string();
    let mut lines = vec![
        json!({"type":"custom-title","customTitle":"Large","sessionId":sid}),
        json!({"type":"user","uuid":"o1","timestamp":"2026-12-23T01:00:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":sid,"message":{"role":"user","content":"start"}}),
    ];
    let chunk = "z".repeat(65_536);
    for idx in 0..70 {
        lines.push(json!({
            "type":"assistant","uuid":format!("pad-{idx}"),"timestamp":"2026-12-23T01:02:00.000Z",
            "cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,
            "sessionId":sid,"message":{"role":"assistant","content":chunk}
        }));
    }
    for (kind, uuid, ts) in [
        ("user", "tail-1", "2026-12-23T01:08:00.000Z"),
        ("assistant", "tail-2", "2026-12-23T01:09:00.000Z"),
        ("system", "tail-3", "2026-12-23T01:10:00.000Z"),
    ] {
        lines.push(json!({"type":kind,"uuid":uuid,"timestamp":ts,"cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":sid}));
    }
    let path = fx.write(&format!("{old}.jsonl"), &lines, 120);
    assert!(fs::metadata(&path).unwrap().len() > 4 * 1024 * 1024);
}

#[test]
fn large_parent_tail_rejects_unmatched_non_final_tail_forks() {
    let fx = DirFixture::new("large-parent-tail");
    let (old, legit, forged) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    write_large_parent(&fx, old);

    let mut legit_lines = compacted_lines(CompactSpec {
        child: legit,
        parent: old,
        parent_first: "o1",
        parent_last: "tail-3",
        restored_title: Some("Large"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_large_ok"),
    });
    for (kind, msg_uuid, ts) in [
        ("assistant", "tail-2", "2026-12-23T01:09:00.000Z"),
        ("user", "tail-1", "2026-12-23T01:08:00.000Z"),
        ("assistant", "pad-69", "2026-12-23T01:02:00.000Z"),
    ] {
        legit_lines.insert(
            1,
            json!({"type":kind,"uuid":Uuid::new_v4().to_string(),"timestamp":ts,"cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":legit.to_string(),"forkedFrom":{"sessionId":old.to_string(),"messageUuid":msg_uuid}}),
        );
    }
    fx.write(&format!("{legit}.jsonl"), &legit_lines, 10);
    assert_eq!(
        prove(&fx.dir, "toolu_large_ok", fx.now),
        Ok(ConversationTarget::root(old))
    );

    let _ = fs::remove_file(fx.dir.join(format!("{legit}.jsonl")));
    let mut forged_lines = compacted_lines(CompactSpec {
        child: forged,
        parent: old,
        parent_first: "o1",
        parent_last: "tail-3",
        restored_title: Some("Large"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_large_forged"),
    });
    forged_lines.insert(
        1,
        json!({"type":"assistant","uuid":Uuid::new_v4().to_string(),"timestamp":"2026-12-23T01:09:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":forged.to_string(),"forkedFrom":{"sessionId":old.to_string(),"messageUuid":"forged-non-tail"}}),
    );
    fx.write(&format!("{forged}.jsonl"), &forged_lines, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_large_forged", fx.now),
        Ok(ConversationTarget::root(forged))
    );
}
