//! Cross-platform end-to-end smoke tests for the native `checklist` binary on Windows and Linux.

use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

fn checklist_bin() -> &'static str {
    env!("CARGO_BIN_EXE_checklist")
}

#[test]
fn version_help_and_invalid_origin_work_natively() {
    let version = Command::new(checklist_bin())
        .arg("--version")
        .output()
        .expect("run checklist --version");
    assert!(version.status.success(), "{version:?}");
    let text = String::from_utf8(version.stdout).unwrap();
    assert!(text.contains(env!("CARGO_PKG_VERSION")), "{text}");

    let help = Command::new(checklist_bin())
        .arg("--help")
        .output()
        .expect("run checklist --help");
    assert!(help.status.success(), "{help:?}");
    let help_text = String::from_utf8(help.stdout).unwrap();
    for cmd in [
        "mcp",
        "server",
        "integration",
        "connect",
        "tools",
        "call",
        "host",
    ] {
        assert!(
            help_text.contains(cmd),
            "missing {cmd} in --help: {help_text}"
        );
    }

    let bad_origin = Command::new(checklist_bin())
        .args(["--server", "http://insecure.example.test", "mcp"])
        .output()
        .expect("run checklist with non-HTTPS origin");
    assert!(!bad_origin.status.success());
    let stderr = String::from_utf8_lossy(&bad_origin.stderr);
    assert!(stderr.contains("HTTPS"), "{stderr}");
}

#[test]
fn disconnected_mcp_stdio_serves_initialize_tools_and_service_info() {
    let mut child = Command::new(checklist_bin())
        .args(["--server", "https://checklist.example.test", "mcp"])
        .env_remove("CHECKLIST_BROKER_FD")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn checklist mcp");

    let frames = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25"}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "service_info", "arguments": {}}}),
    ];
    {
        let mut stdin = child.stdin.take().unwrap();
        for frame in frames {
            writeln!(stdin, "{frame}").unwrap();
        }
    }

    let output = child.wait_with_output().expect("wait for checklist mcp");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let replies: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON-RPC line"))
        .collect();
    assert_eq!(replies.len(), 3, "{replies:?}");
    assert_eq!(replies[0]["id"], 1);
    assert!(replies[0]["result"]["protocolVersion"].is_string());
    assert_eq!(replies[1]["id"], 2);
    assert_eq!(replies[1]["result"]["tools"][0]["name"], "service_info");
    assert_eq!(replies[2]["id"], 3);
    assert_eq!(
        replies[2]["result"]["structuredContent"]["connected"],
        false
    );
    assert!(replies[2]["result"]["structuredContent"]["worker_skill"].is_object());
}

#[cfg(windows)]
fn assert_unsupported(args: &[&str], profile: Option<&std::path::Path>, reason: &str) {
    let mut command = Command::new(checklist_bin());
    command.env_remove("LOCALAPPDATA").env_remove("USERPROFILE");
    if let Some(base) = profile {
        command.env("LOCALAPPDATA", base);
    }
    let output = command
        .args(["--server", "https://checklist.example.test"])
        .args(args)
        .output()
        .expect("run platform-gated command");
    assert_eq!(output.status.code(), Some(1), "{args:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(reason),
        "unexpected error for {args:?}: {stderr}"
    );
}

#[cfg(windows)]
#[test]
fn unix_only_subcommands_refuse_without_reading_or_changing_credentials() {
    use std::fs;

    let reason = "machine host supervisor is not yet available on this platform";
    assert_unsupported(
        &["mcp", "--container"],
        None,
        "container host (`mcp --container`) requires Linux",
    );
    assert_unsupported(&["host"], None, reason);

    let profile = std::env::temp_dir().join(format!("cl-host-{}", std::process::id()));
    fs::create_dir(&profile).unwrap();
    assert_unsupported(&["host"], Some(&profile), reason);
    assert!(!profile.join("Checklist").try_exists().unwrap());

    let dir = profile.join("Checklist").join("credentials");
    fs::create_dir_all(&dir).unwrap();
    let permissions = || {
        let output = Command::new("icacls").arg(&dir).output().unwrap();
        assert!(output.status.success());
        output.stdout
    };
    let before = permissions();
    assert_unsupported(&["host"], Some(&profile), reason);
    assert_eq!(permissions(), before);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    fs::remove_dir_all(profile).unwrap();
}

mod credentials {
    use super::*;
    use std::{fs, path::Path, process::Output};

    const PURPOSE: &str = "checklist-access-token";

    fn invoke(profile: &Path, args: &[&str], input: &[u8]) -> Output {
        let mut child = Command::new(checklist_bin())
            .env("LOCALAPPDATA", profile)
            .env("HOME", profile)
            .env_remove("CHECKLIST_ACCESS_TOKEN")
            .env_remove("CHECKLIST_BROKER_FD")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }

    fn save(profile: &Path, purpose: &str, token: &[u8]) -> Output {
        invoke(
            profile,
            &["credentials", "save", "work", "--purpose", purpose],
            token,
        )
    }

    fn assert_load(profile: &Path, success: bool) {
        let expected = if success {
            "transport error:"
        } else {
            "cannot load private bearer credential"
        };
        for args in [
            &["integration", "connect", "github"][..],
            &[
                "integration",
                "edit",
                "conn",
                "--provider",
                "github",
                "--expected-revision",
                "2",
            ],
        ] {
            // Only the direct bearer route opens the CA bundle. Stop there, before HTTP.
            let mut command = args.to_vec();
            let missing = profile.join("missing.pem");
            command.extend([
                "--token-stdin",
                "--bearer-credential",
                "work",
                "--ca-cert",
                missing.to_str().unwrap(),
            ]);
            let output = invoke(profile, &command, b"");
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(!output.status.success() && output.stdout.is_empty());
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("fixture-token"));
        }
    }

    #[cfg(unix)]
    fn weaken(dir: &Path, file: &Path) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mode = |p: &Path| fs::metadata(p).unwrap().mode() & 0o777;
        assert_eq!(mode(dir), 0o700);
        assert_eq!(mode(file), 0o600);
        assert_eq!(mode(&dir.join(".key")), 0o600);
        fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[cfg(windows)]
    fn weaken(dir: &Path, file: &Path) {
        use checklist_cli_host::win32::{dacl::verify_user_only_dacl, fs::open_nofollow};
        for path in [dir, file] {
            verify_user_only_dacl(&open_nofollow(path, false).unwrap()).unwrap();
        }
        assert!(fs::read(file).unwrap().starts_with(b"cl-dpapi-v1\n"));
        assert!(
            Command::new("icacls")
                .arg(file)
                .args(["/grant", "*S-1-5-32-545:(R)"])
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn credentials_save_verify_and_integration_bearer_credential() {
        let profile = std::env::temp_dir().join(format!("cl-cli-creds-{}", std::process::id()));
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
            .create(&profile)
            .unwrap();
        #[cfg(windows)]
        fs::create_dir(&profile).unwrap();
        #[cfg(unix)]
        let dir = profile.join(".checklist-credentials");
        #[cfg(windows)]
        let dir = profile.join("Checklist").join("credentials");
        let verified = invoke(&profile, &["credentials", "verify"], b"");
        assert!(verified.status.success(), "{verified:?}");
        assert!(
            String::from_utf8(verified.stdout)
                .unwrap()
                .contains(dir.to_str().unwrap())
        );
        let mut token = b"fixture-token".to_vec();
        token.resize(8192, b'x');
        assert!(!save(&profile, PURPOSE, &[b'x'; 8193]).status.success());
        assert!(save(&profile, "other-purpose", &token).status.success());
        assert_load(&profile, false);
        let saved = save(&profile, PURPOSE, &token);
        assert!(
            saved.status.success() && saved.stderr.is_empty(),
            "{saved:?}"
        );
        assert_eq!(
            String::from_utf8(saved.stdout).unwrap().trim(),
            format!("Saved {}", dir.display())
        );
        #[cfg(unix)]
        let file = dir.join("work.cred");
        #[cfg(windows)]
        let file = dir.join("work");
        assert!(
            !fs::read(&file)
                .unwrap()
                .windows(13)
                .any(|w| w == b"fixture-token")
        );
        assert_load(&profile, true);
        weaken(&dir, &file);
        assert_load(&profile, false);
        fs::remove_dir_all(profile).unwrap();
    }
}
