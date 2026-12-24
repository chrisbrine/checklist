//! Negative security tests for copied, forked, and resumed Claude transcripts (CL-839).

use crate::support::{
    BG_COMPACT_TITLE, CompactSpec, DirFixture, compacted_lines, prove, root_lines, tool_call_line,
};
use checklist_cli_container_relay::{ConversationTarget, Refusal};
use serde_json::json;
use uuid::Uuid;

#[test]
fn copied_raw_and_plain_transcript_cannot_inherit_conversation() {
    let fx = DirFixture::new("copied-plain");
    let (old, raw_copy, rewritten_plain) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let old_lines = root_lines(old, "o1", "o2", None, "Victim");
    fx.write(&format!("{old}.jsonl"), &old_lines, 120);

    let mut raw_lines = old_lines;
    raw_lines.push(tool_call_line(
        old,
        "c-raw",
        "toolu_raw_copy",
        "2026-12-23T02:00:00.000Z",
        None,
    ));
    fx.write(&format!("{raw_copy}.jsonl"), &raw_lines, 10);
    assert_eq!(
        prove(&fx.dir, "toolu_raw_copy", fx.now),
        Err(Refusal::NoSessionId)
    );

    let plain_copy = root_lines(
        rewritten_plain,
        "o1",
        "o2",
        Some("toolu_plain_copy"),
        "Victim",
    );
    fx.write(&format!("{rewritten_plain}.jsonl"), &plain_copy, 10);
    assert_eq!(
        prove(&fx.dir, "toolu_plain_copy", fx.now),
        Ok(ConversationTarget::root(rewritten_plain))
    );
}

#[test]
fn copied_compacted_sibling_fails_closed() {
    let fx = DirFixture::new("copied-compacted");
    let (old, real_new, copied_compacted) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    fx.write(
        &format!("{old}.jsonl"),
        &root_lines(old, "o1", "o2", None, "Victim"),
        120,
    );

    let real = compacted_lines(CompactSpec {
        child: real_new,
        parent: old,
        parent_first: "o1",
        parent_last: "o2",
        restored_title: Some("Victim"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_real_new"),
    });
    fx.write(&format!("{real_new}.jsonl"), &real, 10);
    let dup = compacted_lines(CompactSpec {
        child: copied_compacted,
        parent: old,
        parent_first: "o1",
        parent_last: "o2",
        restored_title: Some("Victim"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_dup_copy"),
    });
    fx.write(&format!("{copied_compacted}.jsonl"), &dup, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_dup_copy", fx.now),
        Ok(ConversationTarget::root(copied_compacted))
    );
}

#[test]
fn forked_transcript_without_immediate_compaction_cannot_inherit() {
    let fx = DirFixture::new("forked-plain");
    let (old, plain_fork, fork_then_compact) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    fx.write(
        &format!("{old}.jsonl"),
        &root_lines(old, "o1", "o2", None, "Main"),
        120,
    );

    let sid = plain_fork.to_string();
    let fork_lines = vec![
        json!({"type":"user","uuid":"f1","timestamp":"2026-12-23T01:00:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":sid,"forkedFrom":{"sessionId":old.to_string(),"messageUuid":"o1"}}),
        json!({"type":"system","uuid":"f2","timestamp":"2026-12-23T01:10:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":sid,"forkedFrom":{"sessionId":old.to_string(),"messageUuid":"o2"}}),
        json!({"type":"user","uuid":"f3","timestamp":"2026-12-23T02:00:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":sid,"message":{"role":"user","content":"forked prompt"}}),
        tool_call_line(
            plain_fork,
            "f4",
            "toolu_fork1",
            "2026-12-23T02:00:05.000Z",
            None,
        ),
    ];
    fx.write(&format!("{plain_fork}.jsonl"), &fork_lines, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_fork1", fx.now),
        Ok(ConversationTarget::root(plain_fork))
    );

    let mut late = compacted_lines(CompactSpec {
        child: fork_then_compact,
        parent: old,
        parent_first: "o1",
        parent_last: "o2",
        restored_title: Some("Main"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_fork2"),
    });
    late.insert(
        2,
        json!({"type":"user","uuid":"unforked-early","timestamp":"2026-12-23T01:30:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":fork_then_compact.to_string(),"message":{"role":"user","content":"diverged before compact"}}),
    );
    fx.write(&format!("{fork_then_compact}.jsonl"), &late, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_fork2", fx.now),
        Ok(ConversationTarget::root(fork_then_compact))
    );
}

#[test]
fn forked_transcript_from_still_running_parent_cannot_inherit() {
    let fx = DirFixture::new("forked-diverged");
    let (diverged_parent, diverged_child) = (Uuid::new_v4(), Uuid::new_v4());
    let mut div_parent = root_lines(diverged_parent, "d1", "d2", None, "Live");
    div_parent.push(json!({"type":"user","uuid":"d3-newer","timestamp":"2026-12-23T02:30:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":diverged_parent.to_string(),"message":{"role":"user","content":"still running"}}));
    fx.write(&format!("{diverged_parent}.jsonl"), &div_parent, 20);
    let div_child = compacted_lines(CompactSpec {
        child: diverged_child,
        parent: diverged_parent,
        parent_first: "d1",
        parent_last: "d2",
        restored_title: Some("Live"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_diverged"),
    });
    fx.write(&format!("{diverged_child}.jsonl"), &div_child, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_diverged", fx.now),
        Ok(ConversationTarget::root(diverged_child))
    );
}

#[test]
fn resumed_transcript_of_another_conversation_cannot_inherit_conversation() {
    let fx = DirFixture::new("resumed");
    let (old, handoff_resume, cli_resume_fork) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    fx.write(
        &format!("{old}.jsonl"),
        &root_lines(old, "o1", "o2", None, "Orig"),
        120,
    );

    let handoff = vec![
        json!({"type":"user","uuid":"r1","timestamp":"2026-12-23T03:00:00.000Z","cwd":"/workspaces/checklist","entrypoint":"t3-code","isSidechain":false,"sessionId":handoff_resume.to_string(),"message":{"role":"user","content":format!("Resuming conversation {old}")}}),
        tool_call_line(
            handoff_resume,
            "r2",
            "toolu_handoff",
            "2026-12-23T03:00:05.000Z",
            None,
        ),
    ];
    fx.write(&format!("{handoff_resume}.jsonl"), &handoff, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_handoff", fx.now),
        Ok(ConversationTarget::root(handoff_resume))
    );

    let mut no_bg = compacted_lines(CompactSpec {
        child: cli_resume_fork,
        parent: old,
        parent_first: "o1",
        parent_last: "o2",
        restored_title: Some("Orig"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_resume_cli"),
    });
    no_bg.retain(|line| line["customTitle"] != BG_COMPACT_TITLE);
    fx.write(&format!("{cli_resume_fork}.jsonl"), &no_bg, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_resume_cli", fx.now),
        Ok(ConversationTarget::root(cli_resume_fork))
    );
}
