use super::*;

#[cfg(unix)]
#[test]
fn rollout_workspace_accepts_subdirectories_and_verified_worktree_roots() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    let path = fixture.rollout_path(thread);
    fixture.attach("20", &path);
    let roots = ["/workspaces/app", "/home/agent/.t3/worktrees/app"];
    let subdir = "/workspaces/app/server/crates";
    let worktree_subdir = "/home/agent/.t3/worktrees/app/server";
    assert_eq!(
        prove_for(&fixture, thread, &roots, &meta_line(thread, subdir)),
        Ok(())
    );
    let meta = meta_line(thread, "/workspaces/app");
    assert_eq!(
        prove_for(
            &fixture,
            thread,
            &roots,
            &format!("{meta}{}", turn_line(worktree_subdir))
        ),
        Ok(())
    );
    assert_eq!(
        prove_for(
            &fixture,
            thread,
            &roots,
            &meta_line(thread, worktree_subdir)
        ),
        Ok(())
    );
    for invalid in [
        "/workspaces/app2",
        "/workspaces/app/../app2",
        "/home/agent/.t3/worktrees/app/../../app",
    ] {
        assert_eq!(
            prove_for(&fixture, thread, &roots, &meta_line(thread, invalid)),
            Err(MISMATCH)
        );
        assert_eq!(
            prove_for(
                &fixture,
                thread,
                &roots,
                &format!("{meta}{}", turn_line(invalid))
            ),
            Err(MISMATCH)
        );
    }
}

#[cfg(unix)]
fn prove_for(
    fixture: &Fixture,
    thread: Uuid,
    roots: &[&str],
    records: &str,
) -> Result<(), Refusal> {
    fs::write(fixture.rollout_path(thread), records).unwrap();
    prove(
        fs::read_dir(&fixture.fds).unwrap(),
        fixture.home.to_str().unwrap(),
        thread,
        roots,
        |p| File::open(p),
    )
}

#[cfg(unix)]
#[test]
fn a_single_scratch_scope_accepts_only_its_clean_descendants() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    fixture.attach("20", &fixture.rollout_path(thread));
    let roots = ["/runtime/scratch/session"];
    for (cwd, expected) in [
        ("/runtime/scratch/session", Ok(())),
        ("/runtime/scratch/session/src", Ok(())),
        ("/runtime/scratch/session-other", Err(MISMATCH)),
        ("/runtime/scratch/session/../elsewhere", Err(MISMATCH)),
        ("/workspaces/other-approved", Err(MISMATCH)),
    ] {
        assert_eq!(
            prove_for(&fixture, thread, &roots, &meta_line(thread, cwd)),
            expected
        );
    }
}

#[test]
fn appended_turn_accepts_a_worktree_child_and_refuses_traversal() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    let path = fixture.rollout_path(thread);
    let meta = meta_line(thread, "/workspaces/app");
    let roots = ["/workspaces/app", "/home/agent/.t3/worktrees/app"];
    for (cwd, expected) in [
        ("/home/agent/.t3/worktrees/app/src", Ok(())),
        ("/home/agent/.t3/worktrees/app/src/../..", Err(MISMATCH)),
    ] {
        fs::write(&path, format!("{meta}{}", turn_line(cwd))).unwrap();
        let mut file = File::open(&path).unwrap();
        let len = file.metadata().unwrap().len();
        assert_eq!(
            scan::check_appended(
                &mut file,
                meta.len() as u64,
                len,
                WorkspaceScope::allow(&roots),
                Instant::now() + BUDGET
            ),
            expected
        );
    }
}

#[cfg(unix)]
#[test]
fn ancestor_scratch_scope_excludes_approved_workspaces_and_their_descendants() {
    let fixture = Fixture::new();
    let thread = Uuid::new_v4();
    fixture.attach("20", &fixture.rollout_path(thread));
    let scope = WorkspaceScope {
        allowed: &["/workspaces"],
        excluded: &["/workspaces/a", "/workspaces/b"],
    };
    for (cwd, expected) in [
        ("/workspaces", Ok(())),
        ("/workspaces/scratch", Ok(())),
        ("/workspaces/a2", Ok(())),
        ("/workspaces/a", Err(MISMATCH)),
        ("/workspaces/a/server", Err(MISMATCH)),
        ("/workspaces/b", Err(MISMATCH)),
        ("/workspaces/b/src", Err(MISMATCH)),
    ] {
        fs::write(fixture.rollout_path(thread), meta_line(thread, cwd)).unwrap();
        assert_eq!(
            prove_scoped(
                fs::read_dir(&fixture.fds).unwrap(),
                fixture.home.to_str().unwrap(),
                thread,
                scope,
                |p| File::open(p),
            ),
            expected
        );
    }
}
