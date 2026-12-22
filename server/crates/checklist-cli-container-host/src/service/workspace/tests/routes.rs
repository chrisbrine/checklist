use super::*;

pub(super) fn create_worktree(fixture: &Fixture) -> (std::path::PathBuf, std::path::PathBuf) {
    let approved = &fixture.issuer.workspaces[1];
    let worktree = fixture.dir.join("home/agent/.t3/worktrees/linked");
    fs::create_dir_all(worktree.join("server/crates")).unwrap();
    let target = Path::new(approved).join(".git/worktrees/linked");
    fs::create_dir_all(&target).unwrap();
    let dotgit = worktree.join(".git");
    fs::write(&dotgit, format!("gitdir: {}\n", target.display())).unwrap();
    let backlink = target.join("gitdir");
    fs::write(&backlink, format!("{}\n", dotgit.display())).unwrap();
    (worktree, backlink)
}

const LINKED: &str = "/workspaces/linked";
const LINK_TARGET: &str = "/workspaces/a/.git/worktrees/linked";

/// An unlinked top-level folder, as a dynamic bind sees it.
fn linked_cwd(fixture: &Fixture) -> Cwd {
    let root = &fixture.dir;
    fs::create_dir_all(root.join(&LINKED[1..])).unwrap();
    fs::create_dir_all(root.join(&LINK_TARGET[1..])).unwrap();
    Cwd {
        root: root.clone(),
        dir: Directory {
            path: LINKED.into(),
            identity: dir_identity(root, LINKED).unwrap(),
        },
    }
}

/// What `git worktree repair` writes: the folder's pointer and its backlink.
fn link_to_approved(fixture: &Fixture) -> std::path::PathBuf {
    let root = &fixture.dir;
    let pointer = format!("gitdir: {LINK_TARGET}\n");
    fs::write(root.join(&LINKED[1..]).join(".git"), pointer).unwrap();
    let backlink = root.join(&LINK_TARGET[1..]).join("gitdir");
    fs::write(&backlink, format!("{LINKED}/.git\n")).unwrap();
    backlink
}

#[test]
fn approved_linked_folder_refuses_dynamic_binding_for_both_providers() {
    let fixture = Fixture::new();
    let cwd = linked_cwd(&fixture);
    let backlink = link_to_approved(&fixture);
    let configured: [(String, String); 2] = [
        ("codex".into(), "/workspaces/a".into()),
        ("claude".into(), "/workspaces/b".into()),
    ];
    for (provider, (issuer, path)) in [ProviderKind::Codex, ProviderKind::Claude]
        .into_iter()
        .zip(&configured)
    {
        let own = Issuer {
            name: issuer.clone(),
            container: fixture.issuer.container.clone(),
            provider,
            workspaces: vec![path.clone()],
            codex_shared_app_server: provider == ProviderKind::Codex,
        };
        assert_eq!(
            cwd.linked(&own).unwrap().is_some(),
            provider == ProviderKind::Codex
        );
        assert_eq!(
            cwd.bindable_folder(&fixture.live.id, &configured).err(),
            Some(Refusal::WorkspaceAlreadyApproved)
        );
    }
    fs::write(&backlink, "/workspaces/b/.git\n").unwrap();
    assert!(cwd.bindable_folder(&fixture.live.id, &configured).is_ok());
}

#[test]
fn approved_subdir_has_its_own_cwd_pin_and_uses_the_approved_root_for_capture() {
    let fixture = Fixture::new();
    let dir = fixture.dir.join("workspaces/a/server/crates");
    fs::create_dir_all(&dir).unwrap();
    point(&fixture.dir.join("41/cwd"), &dir);
    let workspace = fixture.route(41).unwrap().unwrap();
    assert!(workspace.repo_bound);
    assert_eq!(workspace.observed_path, dir.to_str().unwrap());
    let root = &fixture.issuer.workspaces[0];
    assert_eq!(workspace.capture_root().unwrap().0, root);
    let thread = Uuid::new_v4();
    let rollout = fixture.hold("40/fd/10", thread, thread, 0);
    turn(&rollout, json!(dir));
    assert_eq!(check(&workspace, thread), Ok(()));
}

#[test]
fn linked_worktree_and_nested_cwd_use_approved_binding_and_observed_checkout() {
    let fixture = Fixture::new();
    let (worktree, _) = create_worktree(&fixture);
    let shim = Process::new(&fixture.dir, 41);
    let thread = Uuid::new_v4();
    let rollout = fixture.hold("40/fd/10", thread, thread, 1);
    for cwd in [&worktree, &worktree.join("server/crates")] {
        point(&fixture.dir.join("41/cwd"), cwd);
        let workspace = fixture.route(41).unwrap().unwrap();
        assert!(workspace.repo_bound);
        assert_eq!(workspace.path, fixture.issuer.workspaces[1]);
        assert_eq!(workspace.observed_path, worktree.to_str().unwrap());
        let checkout_fd = contained::open_dir(Path::new("/"), &workspace.observed_path).unwrap();
        assert_eq!(
            workspace.observed_identity,
            peer::identity(checkout_fd.as_fd()).unwrap()
        );
        assert_eq!(
            workspace.directory_pins()[2].identity,
            shim.cwd_identity().unwrap()
        );
        assert_eq!(
            workspace.capture_root(),
            Some((worktree.to_str().unwrap(), workspace.observed_identity))
        );
        turn(&rollout, json!(cwd));
        assert_eq!(check(&workspace, thread), Ok(()));
        // Fleet's TMPDIR can itself be under /workspaces. Exercise both
        // provider paths explicitly with the observed linked identity.
        let mut linked = workspace;
        linked.observed_path = "/home/agent/.t3/worktrees/linked".into();
        assert!(!linked.git_capture_allowed());
        linked.observed_path = LINKED.into();
        assert!(linked.git_capture_allowed());
    }
}

#[test]
fn linked_workspace_rejects_checkout_replaced_since_cwd_observation() {
    let fixture = Fixture::new();
    let (checkout, _) = create_worktree(&fixture);
    point(&fixture.dir.join("41/cwd"), &checkout.join("server/crates"));
    let cwd = Cwd::read(&Process::new(&fixture.dir, 41)).unwrap();
    let path = checkout.to_str().unwrap();
    let original = contained::open_dir(Path::new("/"), path).unwrap();
    fs::write(checkout.join(".git"), "invalid pointer\n").unwrap();
    fs::rename(&checkout, checkout.with_extension("previous")).unwrap();
    create_worktree(&fixture);
    assert!(worktree::verify(&cwd, |_| true, path, original.as_fd()).is_none());
    assert!(cwd.linked(&fixture.issuer).unwrap().is_none());
    assert!(fixture.route(41).unwrap().unwrap().repo_bound);
}

#[test]
fn broken_or_forged_worktree_pointer_does_not_grant_repo_binding() {
    let fixture = Fixture::new();
    let (worktree, back) = create_worktree(&fixture);
    point(&fixture.dir.join("41/cwd"), &worktree);
    let original = fs::read_to_string(worktree.join(".git")).unwrap();
    let target = back.parent().unwrap();
    let other = fixture.dir.join("other.git");
    fs::write(&other, &original).unwrap();
    fs::write(&back, other.to_str().unwrap()).unwrap();
    assert_fallback(&fixture);
    fs::remove_file(&back).unwrap();
    assert_fallback(&fixture);
    symlink(&other, &back).unwrap();
    assert_fallback(&fixture);
    for path in [
        format!("{}/../linked", target.display()),
        fixture
            .dir
            .join("unapproved/.git/worktrees/linked")
            .display()
            .to_string(),
    ] {
        fs::write(worktree.join(".git"), format!("gitdir: {path}\n")).unwrap();
        assert_fallback(&fixture);
    }
}

fn assert_fallback(fixture: &Fixture) {
    let workspace = fixture.route(41).unwrap().unwrap();
    assert!(!workspace.repo_bound);
    assert_eq!(workspace.path, fixture.issuer.workspaces[0]);
    assert_eq!(workspace.capture_root(), None);
    assert!(!workspace.git_capture_allowed());
}

#[test]
fn shared_scratch_accepts_only_the_pinned_cwd_and_its_children() {
    let fixture = Fixture::new();
    let scratch = fixture.dir.join("home/agent/.t3/scratch/session");
    let nested = scratch.join("src");
    fs::create_dir_all(&nested).unwrap();
    point(&fixture.dir.join("41/cwd"), &scratch);
    assert_fallback(&fixture);
    let workspace = fixture.route(41).unwrap().unwrap();
    assert_eq!(workspace.observed_path, scratch.to_str().unwrap());
    let [scratch_thread, approved_thread] = std::array::from_fn(|_| Uuid::new_v4());
    let rollout = fixture.hold("40/fd/10", scratch_thread, scratch_thread, 0);
    turn(&rollout, json!(scratch));
    fixture.hold("40/fd/11", approved_thread, approved_thread, 1);
    assert_eq!(check(&workspace, scratch_thread), Ok(()));
    turn(&rollout, json!(nested));
    assert_eq!(check(&workspace, scratch_thread), Ok(()));
    assert_eq!(
        check(&workspace, approved_thread),
        Err(Refusal::CodexWorkspaceMismatch)
    );
    point(
        &fixture.dir.join("41/cwd"),
        &fixture.dir.join("workspaces/a"),
    );
    assert_eq!(
        check(&workspace, scratch_thread),
        Err(Refusal::CodexWorkspaceMismatch)
    );
}

#[test]
fn read_only_prefers_verified_linked_workspace_before_any_fallback() {
    let fixture = Fixture::new();
    let (worktree, _) = create_worktree(&fixture);
    point(&fixture.dir.join("41/cwd"), &worktree);
    let config: crate::config::Config = serde_json::from_value(json!({
        "socket": "/fixture.sock",
        "shim_path": "/fixture",
        "shim_sha256": "a".repeat(64),
        "uid": 1000,
        "gid": 1000,
        "providers": [],
        "issuers": [
            {"name":"first", "container": fixture.issuer.container, "provider":"claude",
             "workspaces": [&fixture.issuer.workspaces[0]]},
            {"name":"second", "container": fixture.issuer.container, "provider":"codex",
             "workspaces": &fixture.issuer.workspaces}
        ]
    }))
    .unwrap();
    let resolve = || {
        super::super::super::read_only::select_issuer_workspace(
            &fixture.dir,
            &config,
            41,
            &fixture.issuer.container,
        )
        .unwrap()
        .1
    };
    let linked = resolve();
    assert_eq!(linked.path, fixture.issuer.workspaces[1]);
    assert!(linked.repo_bound);
    let scratch = fixture.dir.join("codex");
    point(&fixture.dir.join("41/cwd"), &scratch);
    let fallback = resolve();
    assert_eq!(fallback.path, fixture.issuer.workspaces[0]);
    assert!(!fallback.repo_bound);
}

#[test]
fn shared_scratch_rooted_at_workspaces_ancestor_refuses_approved_projects() {
    let fixture = Fixture::new();
    let parent_dir = fixture.dir.join("workspaces");
    let scratch_child = parent_dir.join("scratch-other");
    fs::create_dir_all(&scratch_child).unwrap();
    point(&fixture.dir.join("41/cwd"), &parent_dir);
    assert_fallback(&fixture);
    let workspace = fixture.route(41).unwrap().unwrap();
    let [scratch, project_a, project_b] = std::array::from_fn(|_| Uuid::new_v4());
    let rollout = fixture.hold("40/fd/10", scratch, scratch, 0);
    turn(&rollout, json!(parent_dir));
    fixture.hold("40/fd/11", project_a, project_a, 0);
    fixture.hold("40/fd/12", project_b, project_b, 1);
    assert_eq!(check(&workspace, scratch), Ok(()));
    turn(&rollout, json!(scratch_child));
    assert_eq!(check(&workspace, scratch), Ok(()));
    for forbidden in [project_a, project_b] {
        assert_eq!(
            check(&workspace, forbidden),
            Err(Refusal::CodexWorkspaceMismatch)
        );
    }
    turn(&rollout, json!(fixture.dir.join("workspaces/b/nested")));
    assert_eq!(
        check(&workspace, scratch),
        Err(Refusal::CodexWorkspaceMismatch)
    );
}

#[test]
fn shared_codex_allows_nested_approved_workspace_roots_without_self_exclusion() {
    let mut fixture = Fixture::new();
    let nested = fixture.dir.join("workspaces/a/sub");
    fs::create_dir_all(&nested).unwrap();
    let nested_str = nested.to_str().unwrap().to_owned();
    fixture.issuer.workspaces.push(nested_str.clone());
    point(&fixture.dir.join("42/cwd"), &nested);

    let outer = fixture.route(41).unwrap().unwrap();
    let inner = fixture.route(42).unwrap().unwrap();
    assert_eq!(outer.path, fixture.issuer.workspaces[0]);
    assert_eq!(inner.path, nested_str);

    let [outer_thread, inner_thread] = std::array::from_fn(|_| Uuid::new_v4());
    fixture.hold("40/fd/10", outer_thread, outer_thread, 0);
    let inner_rollout = fixture.hold("40/fd/11", inner_thread, inner_thread, 0);
    turn(&inner_rollout, json!(nested));

    assert_eq!(check(&inner, inner_thread), Ok(()));
    assert_eq!(
        check(&inner, outer_thread),
        Err(Refusal::CodexWorkspaceMismatch)
    );
    assert_eq!(check(&outer, outer_thread), Ok(()));
    assert_eq!(
        check(&outer, inner_thread),
        Err(Refusal::CodexWorkspaceMismatch)
    );
}

#[test]
fn linked_checkout_that_is_an_ancestor_of_its_approved_repo_keeps_approved_root_allowed() {
    let mut fixture = Fixture::new();
    let checkout = fixture.dir.join("linked-parent");
    let approved = checkout.join("repo");
    let sibling = checkout.join("sibling");
    fs::create_dir_all(&sibling).unwrap();
    let target = approved.join(".git/worktrees/linked");
    fs::create_dir_all(&target).unwrap();
    let dotgit = checkout.join(".git");
    fs::write(&dotgit, format!("gitdir: {}\n", target.display())).unwrap();
    fs::write(target.join("gitdir"), format!("{}\n", dotgit.display())).unwrap();

    let approved_str = approved.to_str().unwrap().to_owned();
    let sibling_str = sibling.to_str().unwrap().to_owned();
    fixture.issuer.workspaces = vec![approved_str.clone(), sibling_str.clone()];
    point(&fixture.dir.join("41/cwd"), &checkout);

    let workspace = fixture.route(41).unwrap().unwrap();
    assert!(workspace.repo_bound);
    assert_eq!(workspace.path, approved_str);
    assert_eq!(workspace.observed_path, checkout.to_str().unwrap());

    let [repo_thread, checkout_thread, sibling_thread] = std::array::from_fn(|_| Uuid::new_v4());
    fixture.hold("40/fd/10", repo_thread, repo_thread, 0);
    let checkout_rollout = fixture.hold("40/fd/11", checkout_thread, checkout_thread, 0);
    turn(&checkout_rollout, json!(checkout));
    fixture.hold("40/fd/12", sibling_thread, sibling_thread, 1);

    assert_eq!(check(&workspace, repo_thread), Ok(()));
    assert_eq!(check(&workspace, checkout_thread), Ok(()));
    assert_eq!(
        check(&workspace, sibling_thread),
        Err(Refusal::CodexWorkspaceMismatch)
    );
}

#[test]
fn root_linked_checkout_excludes_sibling_workspaces_but_keeps_approved_root() {
    let fixture = Fixture::new();
    let approved = &fixture.issuer.workspaces[0];
    let sibling = &fixture.issuer.workspaces[1];
    let workspace = Workspace {
        path: approved.clone(),
        identity: (1, 1),
        observed_path: "/".into(),
        observed_identity: (1, 2),
        repo_bound: true,
        shared: None,
        cwd: Directory {
            path: "/".into(),
            identity: (1, 2),
        },
    };
    assert_eq!(
        excluded_workspaces(&workspace, &fixture.issuer),
        vec![sibling.clone()]
    );
}

#[test]
fn repaired_worktree_link_makes_a_bound_folder_unbindable_for_the_per_request_check() {
    // Each request of a dynamically bound channel ends in `bindable_folder`
    // (serving.rs `recheck`, CL-586).
    let fixture = Fixture::new();
    let cwd = linked_cwd(&fixture);
    let configured = [("codex".to_owned(), "/workspaces/a".to_owned())];
    assert!(cwd.bindable_folder(&fixture.live.id, &configured).is_ok());
    link_to_approved(&fixture);
    assert_eq!(
        cwd.bindable_folder(&fixture.live.id, &configured).err(),
        Some(Refusal::WorkspaceAlreadyApproved)
    );
}

fn route_key(workspace: &Workspace) -> (String, Identity, String, Identity, bool) {
    let w = workspace;
    let observed = (w.observed_path.clone(), w.observed_identity);
    (
        w.path.clone(),
        w.identity,
        observed.0,
        observed.1,
        w.repo_bound,
    )
}

/// Every request reruns this selection and requires the admitted route
/// (service.rs `route_unchanged`, CL-586): a subdirectory of a linked worktree
/// changes route when the link goes stale, and again when it is relinked to
/// another approved repository.
#[test]
fn linked_subdirectory_route_changes_when_the_link_goes_stale_or_moves() {
    let fixture = Fixture::new();
    let (worktree, backlink) = create_worktree(&fixture);
    point(&fixture.dir.join("41/cwd"), &worktree.join("server/crates"));
    let admitted = route_key(&fixture.route(41).unwrap().unwrap());
    assert!(admitted.4 && admitted.0 == fixture.issuer.workspaces[1]);
    assert_eq!(route_key(&fixture.route(41).unwrap().unwrap()), admitted);
    fs::write(&backlink, "/elsewhere/.git\n").unwrap();
    let stale = route_key(&fixture.route(41).unwrap().unwrap());
    assert!(!stale.4, "a stale link falls back");
    let other = Path::new(&fixture.issuer.workspaces[0]).join(".git/worktrees/linked");
    fs::create_dir_all(&other).unwrap();
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", other.display()),
    )
    .unwrap();
    let dotgit = worktree.join(".git");
    fs::write(other.join("gitdir"), format!("{}\n", dotgit.display())).unwrap();
    let moved = route_key(&fixture.route(41).unwrap().unwrap());
    assert!(moved.4 && moved.0 == fixture.issuer.workspaces[0]);
    assert_ne!(moved, admitted);
}
