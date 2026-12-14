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
        let line = conflict
            .as_ref()
            .map(|(dir, r)| format!("dir={dir} routes={}", ConflictRoute::summary(r)));
        assert_eq!(line, expected);
        assert_participant_filter(&first, &second, conflict.unwrap());
        assert_eq!(route_conflict(&process, &[&exact]), None);
        assert_eq!(route_conflict(&process, &[&linked, &linked]), None);
    }
}

fn assert_participant_filter(first: &Workspace, second: &Workspace, (dir, routes): RouteConflict) {
    use checklist_cli_container_relay::route_conflict::log_and_filter;
    let check = |ws: &Workspace, issuer| {
        log_and_filter(
            ("box", ws.repo_bound, issuer, &ws.path),
            dir.clone(),
            routes.clone(),
        )
        .is_some()
    };
    assert!(check(first, "p1"));
    assert!(check(second, "p2"));
    assert!(!check(first, "p2"));
    assert!(!check(first, "p3"));
}

/// CL-626: in a 3-provider container, an uninvolved fallback provider does not
/// participate in the conflict and must not report it into its fallback project.
#[test]
fn uninvolved_fallback_provider_does_not_participate_in_route_conflict() {
    let fixture = Fixture::new();
    let (worktree, _) = create_worktree(&fixture);
    let checkout = worktree.to_str().unwrap().to_owned();
    let repository = fixture.issuer.workspaces[1].clone();
    let fallback_dir = fixture.issuer.workspaces[0].clone();
    let claude = Issuer {
        name: "box-claude".into(),
        provider: ProviderKind::Claude,
        workspaces: vec![checkout],
        codex_shared_app_server: false,
        ..fixture.issuer.clone()
    };
    let codex = Issuer {
        name: "box-codex".into(),
        provider: ProviderKind::Codex,
        workspaces: vec![repository],
        ..fixture.issuer.clone()
    };
    let gemini = Issuer {
        name: "box-gemini".into(),
        provider: ProviderKind::Gemini,
        workspaces: vec![fallback_dir],
        codex_shared_app_server: false,
        ..fixture.issuer.clone()
    };
    let process = Process::new(&fixture.dir, 42);
    point(&fixture.dir.join("42/cwd"), &worktree);
    let gemini_ws = matching(&process, &gemini).unwrap().unwrap();
    assert!(
        !gemini_ws.repo_bound,
        "gemini fell back to default workspace"
    );
    let (dir, routes) = route_conflict(&process, &[&claude, &codex, &gemini]).unwrap();
    assert_eq!(routes.len(), 2);
    assert!(
        checklist_cli_container_relay::route_conflict::log_and_filter(
            ("box", gemini_ws.repo_bound, &gemini.name, &gemini_ws.path),
            dir,
            routes
        )
        .is_none()
    );
}
