use super::*;

fn build(args: &[&str]) -> Result<Command, &'static str> {
    launch(&args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
}

fn invocation(args: &[&str]) -> Vec<String> {
    let program = build(args).unwrap();
    std::iter::once(program.get_program())
        .chain(program.get_args())
        .map(|s| s.to_str().unwrap().to_owned())
        .collect()
}

#[test]
fn windows_and_linux_invoke_the_same_pinned_shim_with_literal_arguments() {
    let json = r#"{"text":"$x; spaces & quotes"}"#;
    let call = invocation(&["two.roots-1", "call", "task_list", json]);
    let start = call.iter().position(|s| s == "/usr/bin/docker").unwrap();
    assert_eq!(
        &call[start..],
        &[
            "/usr/bin/docker",
            "exec",
            "--user",
            "1000:1000",
            "--workdir",
            "/workspaces/two.roots-1",
            "t3code",
            "/shared/run/checklist-relay/current/queries/two.roots-1",
            "call",
            "task_list",
            json
        ]
    );
    if cfg!(windows) {
        assert_eq!(call[0], "wsl.exe");
        assert_eq!(call[start - 1], "--exec");
    } else {
        assert_eq!(start, 0);
    }
}

#[test]
fn refuses_paths_options_and_non_query_channels() {
    for slug in [
        "/", ".", "..", "../root", "a/b", "x\\y", "--help", "a;b", "",
    ] {
        assert!(build(&[slug, "tools"]).is_err());
    }
    for args in [
        ["mcp", "--container"],
        ["host", "--help"],
        ["call", "--help"],
        ["tools", "x"],
    ] {
        assert!(build(&["game", args[0], args[1]]).is_err());
    }
    assert!(build(&["game", "call", "task_list", "--wait"]).is_err());
}

#[test]
fn handles_a_second_workspace_and_the_optional_browser() {
    assert!(invocation(&["web", "tools"]).contains(&"/workspaces/web".to_owned()));
    assert!(invocation(&["other", "connect"]).contains(&"/workspaces/other".to_owned()));
    assert_eq!(
        invocation(&["game", "version"]).last().unwrap(),
        "--version"
    );
    assert_eq!(
        invocation(&["--web", "example.test"]).last().unwrap(),
        "https://example.test/"
    );
    for input in [
        "http://x",
        "user@host",
        "-flag",
        "a..test",
        "test/path",
        "x?y",
    ] {
        assert!(build(&["--web", input]).is_err());
    }
}
