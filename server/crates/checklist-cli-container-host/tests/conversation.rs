//! The conversation of a call from the provider's own files, through the public interface.

use checklist_cli_container_host::{
    Refusal,
    conversation::{claude_session, claude_session_settled, claude_slug, codex_rollout},
};
use checklist_cli_container_relay::ConversationTarget;
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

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
    assert_eq!(
        found,
        Ok(ConversationTarget::root(Uuid::parse_str(A).unwrap()))
    );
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
    assert_eq!(
        with_link,
        Ok(ConversationTarget::root(Uuid::parse_str(A).unwrap()))
    );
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
    assert_eq!(
        found,
        Ok(ConversationTarget::root(Uuid::parse_str(A).unwrap()))
    );
}

#[test]
fn claude_pinned_recovers_late_flush_and_refuses_sibling_or_stale() {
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
    assert_eq!(
        claude_session_settled(&dir, "toolu_late", budget, Some(a)),
        Ok(ConversationTarget::root(a))
    );
    // Malformed tool_use_id is refused even when pinned.
    assert_eq!(
        claude_session_settled(&dir, "../bad", budget, Some(a)),
        Err(Refusal::NoSessionId)
    );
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
    assert_eq!(
        claude_session_settled(&dir, "toolu_next", budget, Some(a)),
        Ok(ConversationTarget::root(b))
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn claude_finds_subagents_even_without_a_root_transcript() {
    let dir = project();
    let conversation = Uuid::new_v4();
    let calls = dir.join(format!("{conversation}/subagents"));
    fs::create_dir_all(&calls).unwrap();
    let content = line("toolu_child", "mcp__checklist__ticket_get");
    fs::write(calls.join("agent-ae4174ae2b7594fb3.jsonl"), &content).unwrap();
    fs::write(calls.join("invalid.stem.jsonl"), &content).unwrap();
    assert_eq!(
        claude_session(&dir, "toolu_child", SystemTime::now()),
        Ok(ConversationTarget {
            conversation,
            subagent: Some("agent-ae4174ae2b7594fb3".into()),
        })
    );
    fs::write(calls.join("agent-sibling.jsonl"), &content).unwrap();
    assert_eq!(
        claude_session(&dir, "toolu_child", SystemTime::now()),
        Err(Refusal::AmbiguousSession)
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_ignores_symlinked_subagent_parents_directories_and_files() {
    let dir = project();
    let outside = dir.join("outside/subagents");
    fs::create_dir_all(&outside).unwrap();
    let transcript = outside.join("agent-forged.jsonl");
    fs::write(
        &transcript,
        line("toolu_link", "mcp__checklist__ticket_get"),
    )
    .unwrap();
    symlink(outside.parent().unwrap(), dir.join(A)).unwrap();
    fs::create_dir(dir.join(B)).unwrap();
    symlink(&outside, dir.join(format!("{B}/subagents"))).unwrap();
    let safe = dir.join(format!("{}/subagents", Uuid::new_v4()));
    fs::create_dir_all(&safe).unwrap();
    symlink(transcript, safe.join("agent-linked.jsonl")).unwrap();
    assert_eq!(
        claude_session(&dir, "toolu_link", SystemTime::now()),
        Err(Refusal::NoSessionId)
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_root_and_child_match_is_ambiguous_and_newer_child_fences_fallback() {
    let dir = project();
    write_child(&dir, line("toolu_01", "mcp__checklist__ticket_get"));
    fs::File::open(dir.join(format!("{A}.jsonl")))
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        claude_session(&dir, "toolu_01", SystemTime::now()),
        Err(Refusal::AmbiguousSession)
    );
    assert_no_pinned_fallback(&dir);
    fs::remove_dir_all(dir).unwrap();
}

fn set_modified(path: &Path, time: SystemTime) {
    fs::File::open(path).unwrap().set_modified(time).unwrap();
}

fn assert_no_pinned_fallback(dir: &Path) {
    let pinned = Some(A.parse().unwrap());
    assert_eq!(
        claude_session_settled(dir, "toolu_missing", Duration::ZERO, pinned),
        Err(Refusal::NoSessionId)
    );
}

fn write_child(dir: &Path, content: String) -> PathBuf {
    let subdir = dir.join(format!("{A}/subagents"));
    fs::create_dir_all(&subdir).unwrap();
    let child = subdir.join("agent-1.jsonl");
    fs::write(&child, content).unwrap();
    child
}

fn pinned_project() -> PathBuf {
    let dir = project();
    set_modified(
        &dir.join(format!("{B}.jsonl")),
        SystemTime::now() - Duration::from_secs(601),
    );
    dir
}

fn assert_child_fences_until_expired(dir: &Path, child: &Path) {
    let now = SystemTime::now();
    let subdir = child.parent().unwrap();
    set_modified(child, now - Duration::from_secs(120));
    set_modified(subdir, now - Duration::from_secs(601));
    assert_no_pinned_fallback(dir);
    set_modified(child, now - Duration::from_secs(601));
    let pinned = A.parse().unwrap();
    assert_eq!(
        claude_session_settled(dir, "toolu_missing", Duration::ZERO, Some(pinned)),
        Ok(ConversationTarget::root(pinned))
    );
}

#[test]
fn claude_older_recent_child_fences_pinned_root_fallback() {
    let dir = pinned_project();
    let child = write_child(&dir, line("toolu_previous", "Bash"));
    assert_child_fences_until_expired(&dir, &child);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_recent_empty_subagent_directory_fences_pinned_fallback() {
    let dir = pinned_project();
    let subdir = dir.join(format!("{A}/subagents"));
    fs::create_dir_all(&subdir).unwrap();
    assert_no_pinned_fallback(&dir);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_recent_child_under_another_root_fences_pinned_fallback() {
    let dir = pinned_project();
    let subdir = dir.join(format!("{B}/subagents"));
    fs::create_dir_all(&subdir).unwrap();
    let child = subdir.join("agent-other.jsonl");
    fs::write(&child, line("toolu_other", "Bash")).unwrap();
    assert_child_fences_until_expired(&dir, &child);
    set_modified(&subdir, SystemTime::now());
    assert_no_pinned_fallback(&dir);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_caps_recent_candidates_after_ignoring_archived_transcripts() {
    let dir = project();
    let now = SystemTime::now();
    let root = A.parse().unwrap();
    let archived = now - Duration::from_secs(86400);
    let recent = now - Duration::from_secs(10);
    let transcripts: Vec<_> = (0..70)
        .map(|_| dir.join(format!("{}.jsonl", Uuid::new_v4())))
        .collect();
    for path in &transcripts {
        fs::write(path, line("toolu_previous", "Bash")).unwrap();
        set_modified(path, archived);
    }
    assert_eq!(
        claude_session(&dir, "toolu_01", now),
        Ok(ConversationTarget::root(root))
    );
    for path in &transcripts {
        set_modified(path, recent);
    }
    assert_eq!(
        claude_session(&dir, "toolu_01", now),
        Err(Refusal::AmbiguousSession)
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_raw_subagent_scan_limit_prevents_positive_proof() {
    let dir = project();
    let subdir = dir.join(format!("{A}/subagents"));
    fs::create_dir_all(&subdir).unwrap();
    for entry in 0..1024 {
        fs::File::create(subdir.join(entry.to_string())).unwrap();
    }
    assert_eq!(
        claude_session(&dir, "toolu_01", SystemTime::now()),
        Err(Refusal::AmbiguousSession)
    );
    fs::remove_dir_all(dir).unwrap();
}
