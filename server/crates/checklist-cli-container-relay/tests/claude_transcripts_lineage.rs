//! Positive continuity and real-host tests for Claude compaction lineage (CL-839).

#[path = "claude_transcripts_lineage/forged.rs"]
mod forged;
#[path = "claude_transcripts_lineage/hardening.rs"]
mod hardening;
#[path = "claude_transcripts_lineage/security.rs"]
mod security;
#[path = "claude_transcripts_lineage/support.rs"]
mod support;

use checklist_cli_container_relay::{
    ConversationTarget, Refusal, claude_transcripts::pinned_fallback,
};
use serde_json::json;
use support::{
    CompactSpec, DirFixture, LocalAccess, compacted_lines, prove, root_lines, tool_call_line,
};
use uuid::Uuid;

#[test]
fn single_hop_and_multi_hop_compaction_keep_canonical_root() {
    let fx = DirFixture::new("multi-hop");
    let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut a_lines = root_lines(a, "a-first", "a-last", Some("toolu_a1"), "Triage CL-T166");
    a_lines[2]["uuid"] = json!("mid-parent-uuid");
    fx.write(&format!("{a}.jsonl"), &a_lines, 120);

    let mut b_lines = compacted_lines(CompactSpec {
        child: b,
        parent: a,
        parent_first: "a-first",
        parent_last: "a-last",
        restored_title: Some("Triage CL-T166"),
        splice_last_after_compact: true,
        new_tool_id: Some("toolu_b1"),
    });
    b_lines.insert(
        1,
        tool_call_line(
            b,
            "b-copy-a1",
            "toolu_a1",
            "2026-12-23T01:05:00.000Z",
            Some((a, "mid-parent-uuid")),
        ),
    );
    let b_first = b_lines[0]["uuid"].as_str().unwrap().to_owned();
    let b_last = b_lines.last().unwrap()["uuid"].as_str().unwrap().to_owned();
    fx.write(&format!("{b}.jsonl"), &b_lines, 60);

    assert_eq!(
        prove(&fx.dir, "toolu_a1", fx.now),
        Ok(ConversationTarget::root(a))
    );
    assert_eq!(
        prove(&fx.dir, "toolu_b1", fx.now),
        Ok(ConversationTarget::root(a))
    );

    let mut c_lines = compacted_lines(CompactSpec {
        child: c,
        parent: b,
        parent_first: &b_first,
        parent_last: &b_last,
        restored_title: Some("Triage CL-T166"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_c1"),
    });
    c_lines[1]["type"] = json!("assistant");
    fx.write(&format!("{c}.jsonl"), &c_lines, 5);

    assert_eq!(
        prove(&fx.dir, "toolu_c1", fx.now),
        Ok(ConversationTarget::root(a))
    );
    assert_eq!(
        prove(&fx.dir, "toolu_c1", fx.now),
        Ok(ConversationTarget::root(a))
    );
}

#[test]
fn same_file_auto_compaction_keeps_same_conversation() {
    let fx = DirFixture::new("auto-compact");
    let id = Uuid::new_v4();
    let mut lines = root_lines(id, "u1", "u2", None, "CL-814 work");
    lines.push(json!({"type":"system","subtype":"compact_boundary","uuid":"cb1","logicalParentUuid":"u2","timestamp":"2026-12-23T03:00:00.000Z","sessionId":id.to_string(),"compactMetadata":{"trigger":"auto"}}));
    lines.push(tool_call_line(
        id,
        "u3",
        "toolu_auto",
        "2026-12-23T03:01:00.000Z",
        None,
    ));
    fx.write(&format!("{id}.jsonl"), &lines, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_auto", fx.now),
        Ok(ConversationTarget::root(id))
    );
}

#[test]
fn pinned_fallback_follows_verified_compacted_file_and_fences_others() {
    let fx = DirFixture::new("pinned-compact");
    let (old, new_id, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    fx.write(
        &format!("{old}.jsonl"),
        &root_lines(old, "o1", "o2", None, "Work"),
        300,
    );
    let new_lines = compacted_lines(CompactSpec {
        child: new_id,
        parent: old,
        parent_first: "o1",
        parent_last: "o2",
        restored_title: Some("Work"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_prev"),
    });
    fx.write(&format!("{new_id}.jsonl"), &new_lines, 5);
    fx.write(
        &format!("{other}.jsonl"),
        &root_lines(other, "x1", "x2", None, "Other"),
        30,
    );

    assert_eq!(
        pinned_fallback(&LocalAccess, &fx.dir, "toolu_late", Some(old), fx.now),
        Ok(ConversationTarget::root(old))
    );
    fx.write(
        &format!("{other}.jsonl"),
        &root_lines(other, "x1", "x2", None, "Other"),
        1,
    );
    assert_eq!(
        pinned_fallback(&LocalAccess, &fx.dir, "toolu_late", Some(old), fx.now),
        Err(Refusal::NoSessionId)
    );
}

#[test]
fn abandoned_background_compaction_does_not_block_real_switchover() {
    let fx = DirFixture::new("abandoned-bg");
    let (old, real_new, abandoned) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    fx.write(
        &format!("{old}.jsonl"),
        &root_lines(old, "o1", "o2", None, "Task"),
        120,
    );
    let stale_bg = compacted_lines(CompactSpec {
        child: abandoned,
        parent: old,
        parent_first: "o1",
        parent_last: "earlier-u",
        restored_title: None,
        splice_last_after_compact: false,
        new_tool_id: None,
    });
    fx.write(&format!("{abandoned}.jsonl"), &stale_bg, 90);
    let active = compacted_lines(CompactSpec {
        child: real_new,
        parent: old,
        parent_first: "o1",
        parent_last: "o2",
        restored_title: Some("Task"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_real"),
    });
    fx.write(&format!("{real_new}.jsonl"), &active, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_real", fx.now),
        Ok(ConversationTarget::root(old))
    );
}
