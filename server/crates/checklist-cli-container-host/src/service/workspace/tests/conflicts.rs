use super::{routes::create_worktree, *};

/// CL-606: provider P1 approves the checkout exactly; provider P2's approved repository
/// has it as a linked worktree. Both routes keep working and the conflict is reported.
#[test]
fn exact_and_linked_approvals_of_two_providers_keep_both_routes_and_report_it() {
    let fixture = Fixture::new();
    let (worktree, _) = create_worktree(&fixture);
    let checkout = worktree.to_str().unwrap().to_owned();
    let repository = fixture.issuer.workspaces[1].clone();
    let exact = Issuer {
        name: "p1".into(),
        provider: ProviderKind::Claude,
        workspaces: vec![checkout.clone()],
        codex_shared_app_server: false,
        ..fixture.issuer.clone()
    };
    let linked = Issuer {
        name: "p2".into(),
        workspaces: vec![repository.clone()],
        ..fixture.issuer.clone()
    };
    let process = Process::new(&fixture.dir, 41);
    for (cwd, kind) in [
        (worktree.clone(), "exact"),
        (worktree.join("server/crates"), "prefix"),
    ] {
        point(&fixture.dir.join("41/cwd"), &cwd);
        let first = matching(&process, &exact).unwrap().unwrap();
        let second = matching(&process, &linked).unwrap().unwrap();
        assert_eq!(
            (first.path.as_str(), first.repo_bound),
            (checkout.as_str(), true)
        );
        assert_eq!(
            (second.path.as_str(), second.repo_bound),
            (repository.as_str(), true)
        );
        assert_eq!(second.observed_path, checkout);
        assert_eq!(
            first.capture_root().unwrap().0,
            checkout,
            "P1 stages from the checkout"
        );
        assert_eq!(
            second.capture_root().unwrap().0,
            checkout,
            "P2 stages from the checkout"
        );
        let dir = cwd.to_str().unwrap();
        let routes = format!("p1:{kind}:{checkout},p2:linked:{repository}");
        let expected = Some(format!("dir={dir} routes={routes}"));
        let conflict = route_conflict(&process, &[&exact, &linked]);
        let line = conflict.map(|(dir, r)| format!("dir={dir} routes={}", ConflictRoute::summary(&r)));
        assert_eq!(line, expected);
        assert_eq!(route_conflict(&process, &[&exact]), None);
        assert_eq!(route_conflict(&process, &[&linked, &linked]), None);
    }
}
