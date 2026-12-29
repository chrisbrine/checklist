use super::*;
use std::io;

fn append_bytes(path: &str, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().append(true).open(path)?;
    file.write_all(bytes)
}

fn prove_with_counted_appends(
    fixture: &Fixture,
    target: Uuid,
    workspace: &str,
    on_open: impl Fn(usize, &str) -> io::Result<()>,
) -> Result<(), Refusal> {
    let opens = Cell::new(0usize);
    fixture.prove_with(target, workspace, |p| {
        let count = opens.get();
        opens.set(count + 1);
        on_open(count, p)?;
        File::open(p)
    })
}

#[test]
fn unrelated_empty_or_vanished_rollout_does_not_fail_target_proof() {
    let fixture = Fixture::new();
    let target = Uuid::new_v4();
    let empty_sibling = Uuid::new_v4();
    let vanished_sibling = Uuid::new_v4();

    let target_path = fixture.rollout_path(target);
    let empty_path = fixture.rollout_path(empty_sibling);
    let vanished_path = fixture.rollout_path(vanished_sibling);
    fs::write(&target_path, meta_line(target, "/workspaces/darklord")).unwrap();
    fs::write(&empty_path, "").unwrap();

    fixture.attach("10", &empty_path);
    fixture.attach("11", &vanished_path);
    fixture.attach("12", &target_path);

    assert_eq!(
        fixture.prove_default(target, "/workspaces/darklord"),
        Ok(())
    );
    assert_eq!(
        fixture.prove_default(empty_sibling, "/workspaces/darklord"),
        Err(Refusal::Unproven)
    );
    assert_eq!(
        fixture.prove_default(vanished_sibling, "/workspaces/darklord"),
        Err(Refusal::Unproven)
    );
}

#[test]
fn forged_target_id_under_unrelated_filename_still_refuses() {
    let fixture = Fixture::new();
    let target = Uuid::new_v4();
    let sibling = Uuid::new_v4();
    let forged = fixture.rollout_path(sibling);
    fs::write(&forged, meta_line(target, "/workspaces/darklord")).unwrap();
    fixture.attach("10", &forged);
    // Unrelated filenames are skipped without opening so other threads' FDs stay untouched.
    assert_eq!(
        fixture.prove_default(target, "/workspaces/darklord"),
        Err(Refusal::Missing)
    );
    // A matching filename whose header names a different thread ID still refuses Unproven.
    let mismatch = fixture.rollout_path(target);
    fs::write(&mismatch, meta_line(sibling, "/workspaces/darklord")).unwrap();
    fixture.attach("11", &mismatch);
    assert_eq!(
        fixture.prove_default(target, "/workspaces/darklord"),
        Err(Refusal::Unproven)
    );
}

fn attach_rollout(fixture: &Fixture, fd: &str, thread: Uuid, cwd: &str) -> PathBuf {
    let path = fixture.rollout_path(thread);
    fs::write(&path, meta_line(thread, cwd)).unwrap();
    fixture.attach(fd, &path);
    path
}

#[test]
fn skips_unrelated_sibling_fds_without_opening_and_caches_unchanged_rollout() {
    let fixture = Fixture::new();
    let (target, sibling) = (Uuid::new_v4(), Uuid::new_v4());
    let _sibling_path = attach_rollout(&fixture, "10", sibling, "/workspaces/other");
    let target_path = attach_rollout(&fixture, "11", target, "/workspaces/darklord");

    let opened = std::cell::RefCell::new(Vec::<String>::new());
    let prove_recording = || {
        fixture.prove_with(target, "/workspaces/darklord", |path| {
            opened.borrow_mut().push(path.to_owned());
            File::open(path)
        })
    };
    assert_eq!(prove_recording(), Ok(()));
    assert!(
        opened.borrow().iter().all(|path| path == &target_path),
        "unrelated sibling FD should never be opened: {:?}",
        opened.borrow()
    );
    let meta = fs::metadata(&target_path).unwrap();
    let target_id = path_identity(&target_path).unwrap();
    assert_eq!(
        cached_cwd(target_id, &meta, target).as_deref(),
        Some("/workspaces/darklord")
    );
    assert_eq!(prove_recording(), Ok(()));
    append_bytes(
        target_path.to_str().unwrap(),
        turn_line("/workspaces/other").as_bytes(),
    )
    .unwrap();
    assert_eq!(
        fixture.prove_default(target, "/workspaces/darklord"),
        Err(Refusal::WorkspaceMismatch)
    );
    assert_eq!(fixture.prove_default(target, "/workspaces/other"), Ok(()));
    let updated_meta = fs::metadata(&target_path).unwrap();
    assert_eq!(
        cached_cwd(target_id, &updated_meta, target).as_deref(),
        Some("/workspaces/other")
    );
}

#[test]
fn parallel_burst_appends_during_recheck_succeed_while_scope_change_refuses() {
    let fixture = Fixture::new();
    let target = Uuid::new_v4();
    let path = fixture.rollout_path(target);
    fs::write(&path, meta_line(target, "/workspaces/darklord")).unwrap();
    fixture.attach("10", &path);

    let ok = prove_with_counted_appends(&fixture, target, "/workspaces/darklord", |count, p| {
        if (1..=5).contains(&count) {
            append_bytes(
                p,
                format!("{{\"type\":\"event_msg\",\"payload\":{{\"n\":{count}}}}}\n").as_bytes(),
            )?;
        }
        Ok(())
    });
    assert_eq!(ok, Ok(()));

    let mismatch =
        prove_with_counted_appends(&fixture, target, "/workspaces/darklord", |count, p| {
            if (1..=4).contains(&count) {
                append_bytes(
                    p,
                    format!("{{\"type\":\"event_msg\",\"payload\":{{\"n\":{count}}}}}\n")
                        .as_bytes(),
                )?;
            } else if count == 5 {
                append_bytes(p, turn_line("/workspaces/other").as_bytes())?;
            }
            Ok(())
        });
    assert_eq!(mismatch, Err(Refusal::WorkspaceMismatch));
}

#[test]
fn partial_header_on_unrelated_sibling_does_not_fail_target_proof() {
    let fixture = Fixture::new();
    let target = Uuid::new_v4();
    let sibling = Uuid::new_v4();
    let target_path = fixture.rollout_path(target);
    let sibling_path = fixture.rollout_path(sibling);
    fs::write(&target_path, meta_line(target, "/workspaces/darklord")).unwrap();
    fs::write(
        &sibling_path,
        format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{sibling}\""),
    )
    .unwrap();
    fixture.attach("10", &sibling_path);
    fixture.attach("11", &target_path);

    assert_eq!(
        fixture.prove_default(target, "/workspaces/darklord"),
        Ok(())
    );
    assert_eq!(
        fixture.prove_default(sibling, "/workspaces/darklord"),
        Err(Refusal::Unproven)
    );
}

#[test]
fn large_line_spanning_old_len_and_sustained_appends_prove_cleanly() {
    let fixture = Fixture::new();
    let target = Uuid::new_v4();
    let path = fixture.rollout_path(target);
    let big_incomplete = format!(
        "{}{}{{\"type\":\"event_msg\",\"payload\":{{\"blob\":\"{}",
        meta_line(target, "/workspaces/darklord"),
        turn_line("/workspaces/darklord"),
        "b".repeat(CHUNK as usize + 64 * 1024),
    );
    fs::write(&path, &big_incomplete).unwrap();
    fixture.attach("10", &path);

    let ok = prove_with_counted_appends(&fixture, target, "/workspaces/darklord", |count, p| {
        if count == 1 {
            append_bytes(p, b"\"}}\n")?;
        } else if (2..=12).contains(&count) {
            append_bytes(
                p,
                format!("{{\"type\":\"event_msg\",\"payload\":{{\"n\":{count}}}}}\n").as_bytes(),
            )?;
        }
        Ok(())
    });
    assert_eq!(ok, Ok(()));
}
