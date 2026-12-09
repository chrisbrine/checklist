use super::*;
use std::{
    cell::Cell,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::symlink,
    path::PathBuf,
};

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    fds: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("cl-rollout-test-{}", Uuid::new_v4()));
        let home = root.join("home/.codex");
        let fds = root.join("fd");
        fs::create_dir_all(home.join("sessions/2026/12/09")).unwrap();
        fs::create_dir_all(&fds).unwrap();
        Self { root, home, fds }
    }

    fn rollout_path(&self, thread: Uuid) -> PathBuf {
        self.home
            .join(format!("sessions/2026/12/09/rollout-2026-12-09T12-00-00-{thread}.jsonl"))
    }

    fn attach(&self, name: &str, target: &Path) {
        symlink(target, self.fds.join(name)).unwrap();
    }

    fn prove_with(
        &self,
        thread: Uuid,
        workspace: &str,
        open: impl Fn(&str) -> std::io::Result<File>,
    ) -> Result<(), Refusal> {
        prove(
            fs::read_dir(&self.fds).unwrap(),
            self.home.to_str().unwrap(),
            thread,
            workspace,
            open,
        )
    }

    fn prove_default(&self, thread: Uuid, workspace: &str) -> Result<(), Refusal> {
        self.prove_with(thread, workspace, |p| File::open(p))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn meta_line(thread: Uuid, cwd: &str) -> String {
    format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{thread}\",\"cwd\":\"{cwd}\"}}}}\n")
}

fn turn_line(cwd: &str) -> String {
    format!("{{\"type\":\"turn_context\",\"payload\":{{\"cwd\":\"{cwd}\"}}}}\n")
}

fn on_second_open(
    fixture: &Fixture,
    thread: Uuid,
    workspace: &str,
    mutate: impl Fn(&str) -> std::io::Result<()>,
) -> Result<(), Refusal> {
    let opens = Cell::new(0usize);
    fixture.prove_with(thread, workspace, |p| {
        let count = opens.get();
        opens.set(count + 1);
        if count == 1 {
            mutate(p)?;
        }
        File::open(p)
    })
}

#[test]
fn proves_large_rollout_past_old_four_mib_tail_limit() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    let path = fixture.rollout_path(thread);
    let mut file = File::create(&path).unwrap();
    file.write_all(meta_line(thread, "/workspaces/other").as_bytes())
        .unwrap();
    file.write_all(turn_line("/workspaces/darklord").as_bytes())
        .unwrap();
    let filler = format!(
        "{{\"type\":\"response_item\",\"payload\":{{\"text\":\"{}\"}}}}\n",
        "x".repeat(4000)
    );
    for _ in 0..1400 {
        file.write_all(filler.as_bytes()).unwrap();
    }
    file.sync_all().unwrap();
    fixture.attach("18", &path);

    assert_eq!(fixture.prove_default(thread, "/workspaces/darklord"), Ok(()));
    assert_eq!(
        fixture.prove_default(thread, "/workspaces/checklist"),
        Err(Refusal::WorkspaceMismatch)
    );
}

#[test]
fn allows_concurrent_append_without_changing_workspace_and_rejects_workspace_change() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    let path = fixture.rollout_path(thread);
    fs::write(
        &path,
        format!(
            "{}{}",
            meta_line(thread, "/workspaces/darklord"),
            turn_line("/workspaces/darklord")
        ),
    )
    .unwrap();
    fixture.attach("18", &path);

    let ok = on_second_open(&fixture, thread, "/workspaces/darklord", |p| {
        OpenOptions::new()
            .append(true)
            .open(p)?
            .write_all(b"{\"type\":\"event_msg\",\"payload\":{\"ok\":true}}\n")
    });
    assert_eq!(ok, Ok(()));

    let moved = on_second_open(&fixture, thread, "/workspaces/darklord", |p| {
        OpenOptions::new()
            .append(true)
            .open(p)?
            .write_all(turn_line("/workspaces/other").as_bytes())
    });
    assert_eq!(moved, Err(Refusal::WorkspaceMismatch));
}

#[test]
fn handles_trailing_incomplete_line_during_active_write() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    let path = fixture.rollout_path(thread);
    fs::write(
        &path,
        format!(
            "{}{}{{\x22type\x22:\x22event_msg\x22",
            meta_line(thread, "/workspaces/darklord"),
            turn_line("/workspaces/darklord")
        ),
    )
    .unwrap();
    fixture.attach("18", &path);
    assert_eq!(fixture.prove_default(thread, "/workspaces/darklord"), Ok(()));
}

#[test]
fn rejects_truncation_during_recheck_and_falls_back_to_session_meta_cwd() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    let path = fixture.rollout_path(thread);
    fs::write(&path, meta_line(thread, "/workspaces/darklord")).unwrap();
    fixture.attach("18", &path);

    assert_eq!(fixture.prove_default(thread, "/workspaces/darklord"), Ok(()));
    let truncated = on_second_open(&fixture, thread, "/workspaces/darklord", |p| {
        fs::write(p, "{}\n")
    });
    assert_eq!(truncated, Err(Refusal::Unproven));
}

#[test]
fn rejects_short_read_if_file_truncated_before_check_appended() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    let path = fixture.rollout_path(thread);
    fs::write(&path, meta_line(thread, "/workspaces/darklord")).unwrap();
    let mut file = File::open(&path).unwrap();
    let err = scan::check_appended(
        &mut file,
        10,
        1024,
        "/workspaces/darklord",
        Instant::now() + BUDGET,
    );
    assert_eq!(err, Err(Refusal::Unproven));
}

#[test]
fn streams_multi_chunk_appends_in_check_appended() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    let path = fixture.rollout_path(thread);
    let initial = format!(
        "{}{}",
        meta_line(thread, "/workspaces/darklord"),
        turn_line("/workspaces/darklord")
    );
    fs::write(&path, &initial).unwrap();
    let old_len = initial.len() as u64;
    let mut writer = OpenOptions::new().append(true).open(&path).unwrap();
    let filler = format!(
        "{{\"type\":\"event_msg\",\"payload\":{{\"pad\":\"{}\"}}}}\n",
        "a".repeat(4000)
    );
    for _ in 0..300 {
        writer.write_all(filler.as_bytes()).unwrap();
    }
    writer.sync_all().unwrap();
    let new_len = fs::metadata(&path).unwrap().len();
    assert!(new_len - old_len > CHUNK);

    let mut file = File::open(&path).unwrap();
    assert_eq!(
        scan::check_appended(
            &mut file,
            old_len,
            new_len,
            "/workspaces/darklord",
            Instant::now() + BUDGET,
        ),
        Ok(())
    );

    writer
        .write_all(turn_line("/workspaces/other").as_bytes())
        .unwrap();
    writer.sync_all().unwrap();
    let moved_len = fs::metadata(&path).unwrap().len();
    assert_eq!(
        scan::check_appended(
            &mut file,
            old_len,
            moved_len,
            "/workspaces/darklord",
            Instant::now() + BUDGET,
        ),
        Err(Refusal::WorkspaceMismatch)
    );
}
