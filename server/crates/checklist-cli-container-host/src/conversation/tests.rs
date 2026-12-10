use super::*;
use std::{os::unix::fs::symlink, path::PathBuf};

const A: &str = "11111111-2222-4333-8444-555555555555";
const B: &str = "66666666-7777-4888-8999-aaaaaaaaaaaa";

fn line(id: &str, name: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\"}}]}}}}\n"
    )
}

fn project() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cl-transcripts-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{A}.jsonl")),
        line("toolu_01", "mcp__checklist__ticket_get"),
    )
    .unwrap();
    fs::write(dir.join(format!("{B}.jsonl")), line("toolu_02", "Bash")).unwrap();
    dir
}

#[test]
fn claude_finds_the_one_transcript_with_the_checklist_call() {
    let dir = project();
    let now = SystemTime::now();
    let found = claude_session(&dir, "toolu_01", now);
    let other_tool = claude_session(&dir, "toolu_02", now);
    let missing = claude_session(&dir, "toolu_03", now);
    let malformed = claude_session(&dir, "../x", now);
    let stale = claude_session(&dir, "toolu_01", now + Duration::from_secs(3600));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(found, Ok(Uuid::parse_str(A).unwrap()));
    assert_eq!(other_tool, Err(Refusal::NoSessionId));
    assert_eq!(missing, Err(Refusal::NoSessionId));
    assert_eq!(malformed, Err(Refusal::NoSessionId));
    assert_eq!(stale, Err(Refusal::NoSessionId));
}

#[test]
fn claude_refuses_two_transcripts_and_ignores_symlinks() {
    let dir = project();
    let outside = dir.join("outside.txt");
    fs::write(&outside, line("toolu_01", "mcp__checklist__ticket_get")).unwrap();
    symlink(&outside, dir.join(format!("{}.jsonl", Uuid::new_v4()))).unwrap();
    let with_link = claude_session(&dir, "toolu_01", SystemTime::now());
    fs::write(
        dir.join(format!("{B}.jsonl")),
        line("toolu_01", "mcp__checklist__ticket_get"),
    )
    .unwrap();
    let two = claude_session(&dir, "toolu_01", SystemTime::now());
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(with_link, Ok(Uuid::parse_str(A).unwrap()));
    assert_eq!(two, Err(Refusal::AmbiguousSession));
}

#[test]
fn codex_needs_one_open_rollout_or_a_matching_thread() {
    let home = "/home/agent/.codex";
    let rollout =
        |id: &str| format!("{home}/sessions/2026/12/08/rollout-2026-12-08T09-00-00-{id}.jsonl");
    let a = Uuid::parse_str(A).unwrap();
    let b = Uuid::parse_str(B).unwrap();
    let one = vec![rollout(A), "pipe:[9]".into(), "/tmp/x.jsonl".into()];
    let two = vec![rollout(A), rollout(B)];
    assert_eq!(codex_rollout(&one, home, None), Ok(a));
    assert_eq!(
        codex_rollout(&one, home, Some(b)),
        Err(Refusal::NoSessionId)
    );
    assert_eq!(
        codex_rollout(&two, home, None),
        Err(Refusal::AmbiguousSession)
    );
    assert_eq!(codex_rollout(&two, home, Some(b)), Ok(b));
    assert_eq!(codex_rollout(&[], home, None), Err(Refusal::NoSessionId));
    let deleted = vec![format!("{} (deleted)", rollout(A))];
    assert_eq!(
        codex_rollout(&deleted, home, None),
        Err(Refusal::NoSessionId)
    );
}

#[test]
fn claude_slug_replaces_every_non_alphanumeric_character() {
    assert_eq!(
        claude_slug("/workspaces/Checklist.app"),
        "-workspaces-Checklist-app"
    );
}

#[test]
fn claude_skips_a_fifo_without_waiting_for_a_writer() {
    let dir = project();
    let fifo = dir.join("77777777-8888-4999-8aaa-bbbbbbbbbbbb.jsonl");
    let path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: mkfifo reads one NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let found = claude_session(&dir, "toolu_01", SystemTime::now());
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(found, Ok(Uuid::parse_str(A).unwrap()));
}

#[test]
fn claude_pinned_recovers_late_flush_and_refuses_sibling_subagent_or_stale() {
    let dir = std::env::temp_dir().join(format!("cl-pinned-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let a = Uuid::parse_str(A).unwrap();
    let b = Uuid::parse_str(B).unwrap();
    let budget = Duration::from_millis(60);
    // Only transcript A exists and is freshly written -> pinned fallback recovers.
    fs::write(
        dir.join(format!("{A}.jsonl")),
        line("toolu_01", "mcp__checklist__task_list"),
    )
    .unwrap();
    assert_eq!(claude_session_settled(&dir, "toolu_late", budget, Some(a)), Ok(a));
    // Malformed tool_use_id is refused even when pinned.
    assert_eq!(
        claude_session_settled(&dir, "../bad", budget, Some(a)),
        Err(Refusal::NoSessionId)
    );
    // Stale beyond PINNED_RECENT (60s) is refused.
    assert_eq!(
        pinned_fallback(&dir, "toolu_late", Some(a), SystemTime::now() + Duration::from_secs(90)),
        Err(Refusal::NoSessionId)
    );
    // Subagent transcript holding the tool_use_id refuses parent fallback.
    let sub = dir.join(format!("{A}/subagents"));
    fs::create_dir_all(&sub).unwrap();
    fs::write(
        sub.join("agent-1.jsonl"),
        line("toolu_sub", "mcp__checklist__task_list"),
    )
    .unwrap();
    assert_eq!(
        claude_session_settled(&dir, "toolu_sub", budget, Some(a)),
        Err(Refusal::NoSessionId)
    );
    fs::remove_dir_all(dir.join(A)).unwrap();
    // A newer sibling transcript (e.g. after /clear) blocks fallback to A.
    thread::sleep(Duration::from_millis(15));
    fs::write(dir.join(format!("{B}.jsonl")), line("toolu_other", "Bash")).unwrap();
    assert_eq!(
        claude_session_settled(&dir, "toolu_late", budget, Some(a)),
        Err(Refusal::NoSessionId)
    );
    // Exact match in B switches cleanly to B.
    fs::write(
        dir.join(format!("{B}.jsonl")),
        line("toolu_next", "mcp__checklist__task_list"),
    )
    .unwrap();
    assert_eq!(claude_session_settled(&dir, "toolu_next", budget, Some(a)), Ok(b));
    fs::remove_dir_all(&dir).unwrap();
}
