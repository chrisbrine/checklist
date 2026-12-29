use super::*;
use std::collections::BTreeMap;

fn build_with(
    args: &[&str],
    windows: bool,
    env: &BTreeMap<&str, &str>,
) -> Result<Command, &'static str> {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    launch_with(&owned, windows, |key| env.get(key).map(|v| (*v).to_owned()))
}

fn build(args: &[&str]) -> Result<Command, &'static str> {
    build_with(args, cfg!(windows), &BTreeMap::new())
}

fn format_cmd(program: Command) -> Vec<String> {
    std::iter::once(program.get_program())
        .chain(program.get_args())
        .map(|s| s.to_str().unwrap().to_owned())
        .collect()
}

fn invocation(args: &[&str]) -> Vec<String> {
    format_cmd(build(args).unwrap())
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
    let expected_web = if cfg!(windows) {
        "$ErrorActionPreference='Stop'; Start-Process -FilePath 'https://example.test/'"
    } else {
        "https://example.test/"
    };
    assert_eq!(
        invocation(&["--web", "example.test"]).last().unwrap(),
        expected_web
    );
    for input in [
        "http://x",
        "user@host",
        "-flag",
        "a..test",
        "test/path",
        "x?y",
        "",
        "example.test.",
    ] {
        assert!(build(&["--web", input]).is_err());
    }
}

#[test]
fn enforces_rfc1035_total_hostname_and_label_limits() {
    let label63 = "a".repeat(63);
    let label64 = "a".repeat(64);
    let max253 = format!("{label63}.{label63}.{label63}.{}", "b".repeat(61));
    let over254 = format!("{label63}.{label63}.{label63}.{}", "b".repeat(62));
    assert_eq!(max253.len(), 253);
    assert_eq!(over254.len(), 254);
    assert!(build(&["--web", &max253]).is_ok());
    assert!(build(&["--web", &over254]).is_err());
    assert!(build(&["--web", &format!("{label64}.test")]).is_err());
}

#[test]
fn windows_browser_uses_powershell_stop_instead_of_rundll32() {
    let env = BTreeMap::new();
    let win = format_cmd(build_with(&["--web", "example.test"], true, &env).unwrap());
    assert_eq!(win[0], "powershell.exe");
    assert_ne!(win[0], "rundll32.exe");
    assert!(win.contains(&"-NoProfile".to_owned()));
    assert!(win.contains(&"-NonInteractive".to_owned()));
    assert!(win.last().unwrap().contains(
        "$ErrorActionPreference='Stop'; Start-Process -FilePath 'https://example.test/'"
    ));
    let linux = format_cmd(build_with(&["--web", "example.test"], false, &env).unwrap());
    assert_eq!(linux, vec!["xdg-open", "https://example.test/"]);
}

#[test]
fn applies_and_validates_optional_env_overrides() {
    let mut env = BTreeMap::from([
        ("CHECKLIST_RELAY_CONTAINER", "agent-box"),
        ("CHECKLIST_RELAY_QUERIES", "/opt/relay/queries"),
        ("CHECKLIST_RELAY_WEB_HOST", "web.example.test"),
        ("CHECKLIST_WSL_DISTRO", "Ubuntu-24.04"),
    ]);
    let win_call = format_cmd(build_with(&["game", "tools"], true, &env).unwrap());
    assert_eq!(
        win_call,
        vec![
            "wsl.exe",
            "--distribution",
            "Ubuntu-24.04",
            "--exec",
            "/usr/bin/docker",
            "exec",
            "--user",
            "1000:1000",
            "--workdir",
            "/workspaces/game",
            "agent-box",
            "/opt/relay/queries/game",
            "tools",
        ]
    );
    let web = format_cmd(build_with(&["--web"], false, &env).unwrap());
    assert_eq!(web, vec!["xdg-open", "https://web.example.test/"]);

    env.insert("CHECKLIST_RELAY_CONTAINER", "../bad");
    assert!(build_with(&["game", "tools"], false, &env).is_err());
    env.insert("CHECKLIST_RELAY_CONTAINER", "agent-box");

    for bad_queries in ["relative/path", "/a/../b", "/a//b", "/a/b/", "/"] {
        env.insert("CHECKLIST_RELAY_QUERIES", bad_queries);
        assert!(build_with(&["game", "tools"], false, &env).is_err());
    }
    env.insert("CHECKLIST_RELAY_QUERIES", "/opt/relay/queries");

    env.insert("CHECKLIST_RELAY_WEB_HOST", "bad host");
    assert!(build_with(&["--web"], false, &env).is_err());
}
