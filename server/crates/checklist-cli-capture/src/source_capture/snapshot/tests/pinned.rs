use super::{Fixture, catalog, create_dir_link, git_command};
use crate::source_capture::{
    paths::open_git_root as open_root,
    snapshot::{CaptureSelection, CapturedSource, sha, stage, stage_into},
    workspace::{BoundWorkspace, identity, unnamed_stage},
};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    fs,
    io::{self, Read, Seek},
    path::Path,
};

fn pin(path: &Path) -> (u64, u64) {
    identity(&open_root(path).unwrap()).unwrap()
}

fn capture_into(workspace: &BoundWorkspace) -> io::Result<(Vec<u8>, CapturedSource)> {
    let mut output = unnamed_stage()?;
    let captured = stage_into(workspace, CaptureSelection::default(), &mut output, || Ok(()))?;
    output.rewind()?;
    let mut archive = Vec::new();
    output.read_to_end(&mut archive)?;
    Ok((archive, captured))
}

fn refusal(result: io::Result<impl Sized>) -> String {
    result.err().expect("refused").to_string()
}

#[test]
fn pinned_root_captures_into_a_caller_file() {
    let fixture = Fixture::new();
    fixture.setup();
    let workspace = BoundWorkspace::from_pinned_root(&fixture.repo, pin(&fixture.repo)).unwrap();
    let (archive, captured) = capture_into(&workspace).unwrap();
    let (manifest, index) = catalog(&archive);
    assert_eq!(captured.bytes as usize, archive.len());
    assert_eq!(captured.archive_sha256, sha(&archive));
    assert_eq!(captured.sha256, sha(manifest));
    assert_eq!(
        index["files"]["extra.txt"]["sha256"],
        sha(b"untracked bytes\n")
    );

    // The native entry point gives the same archive for the same workspace.
    let observed = BoundWorkspace::from_observed_root(&fixture.repo, &fixture.binding()).unwrap();
    let (mut native, native_capture) =
        stage(&observed, CaptureSelection::default(), || Ok(())).unwrap();
    let mut native_archive = Vec::new();
    native.read_to_end(&mut native_archive).unwrap();
    assert_eq!(native_archive, archive);
    assert_eq!(native_capture.archive_sha256, captured.archive_sha256);

    // The trusted parent reads the helper's report back; it accepts no extra field.
    let report = serde_json::to_value(&captured).unwrap();
    let parsed: CapturedSource = serde_json::from_value(report.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed).unwrap(), report);
    let mut extended = report;
    extended["proof_level"] = "container_host".into();
    assert!(serde_json::from_value::<CapturedSource>(extended).is_err());
}

#[test]
fn pinned_root_refuses_links_other_inodes_and_replaced_roots() {
    let fixture = Fixture::new();
    fixture.setup();
    let pinned = pin(&fixture.repo);
    let link = fixture.base.join("workspace-link");
    create_dir_link(&fixture.repo, &link);
    for path in [link.as_path(), Path::new("repo"), Path::new("/")] {
        let result = BoundWorkspace::from_pinned_root(path, pinned);
        assert_eq!(refusal(result), "ROOT_MISMATCH", "{}", path.display());
    }
    let through_link = fixture.base.join("workspace-link").join("manual");
    let result = BoundWorkspace::from_pinned_root(&through_link, pin(&fixture.repo.join("manual")));
    assert_eq!(refusal(result), "ROOT_MISMATCH");
    #[cfg(windows)]
    let _ = fs::remove_dir(&link);
    let other = (pinned.0, pinned.1 + 1);
    let result = BoundWorkspace::from_pinned_root(&fixture.repo, other);
    assert_eq!(refusal(result), "ROOT_MISMATCH");

    let workspace = BoundWorkspace::from_pinned_root(&fixture.repo, pinned).unwrap();
    fs::rename(&fixture.repo, fixture.base.join("former")).unwrap();
    fs::create_dir(&fixture.repo).unwrap();
    let result = BoundWorkspace::from_pinned_root(&fixture.repo, pinned);
    assert_eq!(refusal(result), "ROOT_MISMATCH");
    assert_eq!(refusal(capture_into(&workspace)), "ROOT_MISMATCH");
}

#[test]
fn git_file_or_link_to_an_outside_repository_is_refused() {
    let fixture = Fixture::new();
    let outside = fixture.base.join("outside");
    fs::create_dir(&outside).unwrap();
    let exit = git_command(&outside).args(["init", "-q"]).status().unwrap();
    assert!(exit.success());
    fixture.put("source.txt", b"workspace bytes\n");
    let gitdir = format!("gitdir: {}\n", outside.join(".git").display());
    fixture.put(".git", gitdir.as_bytes());
    let workspace = BoundWorkspace::from_pinned_root(&fixture.repo, pin(&fixture.repo)).unwrap();
    assert_eq!(
        refusal(capture_into(&workspace)),
        "SOURCE_PATH_OUTSIDE_SCOPE"
    );

    fs::rename(fixture.repo.join(".git"), fixture.base.join("gitfile")).unwrap();
    create_dir_link(&outside.join(".git"), &fixture.repo.join(".git"));
    assert_eq!(
        refusal(capture_into(&workspace)),
        "SOURCE_PATH_OUTSIDE_SCOPE"
    );
    #[cfg(windows)]
    let _ = fs::remove_dir(fixture.repo.join(".git"));
}

#[cfg(unix)]
#[test]
fn repository_hooks_fsmonitor_and_filters_do_not_run() {
    let fixture = Fixture::new();
    fixture.setup();
    let marker = fixture.base.join("program-ran");
    let program = fixture.base.join("program.sh");
    let script = format!("#!/bin/sh\necho ran >> '{}'\n", marker.display());
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let hooks = fixture.base.join("hooks");
    fs::create_dir(&hooks).unwrap();
    for hook in [
        "post-index-change",
        "reference-transaction",
        "post-checkout",
    ] {
        fs::copy(&program, hooks.join(hook)).unwrap();
    }
    let program = program.to_str().unwrap();
    for (key, value) in [
        ("core.fsmonitor", program),
        ("core.hooksPath", hooks.to_str().unwrap()),
        ("core.pager", program),
        ("core.sshCommand", program),
        ("filter.probe.clean", program),
        ("filter.probe.smudge", program),
        ("filter.probe.process", program),
        ("diff.probe.textconv", program),
    ] {
        fixture.git(&["config", key, value]);
    }
    fixture.put(".gitattributes", b"* filter=probe diff=probe\n");
    let workspace = BoundWorkspace::from_pinned_root(&fixture.repo, pin(&fixture.repo)).unwrap();
    let (_, captured) = capture_into(&workspace).unwrap();
    assert!(captured.bytes > 0);
    assert!(!marker.exists(), "a repository program ran during capture");
}

#[test]
fn additional_paths_include_ignored_files_and_require_existing_entries() {
    let fixture = Fixture::new();
    fixture.setup();
    let workspace = BoundWorkspace::from_pinned_root(&fixture.repo, pin(&fixture.repo)).unwrap();
    let paths = ["extra.txt".to_owned(), "private.txt".to_owned()];
    let (mut file, capture) = stage(
        &workspace,
        CaptureSelection {
            include_paths: &[],
            additional_paths: &paths,
        },
        || Ok(()),
    )
    .unwrap();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    let (manifest, index) = catalog(&bytes);
    assert_eq!(index["additional_paths"], serde_json::json!(paths));
    assert_eq!(capture.sha256, sha(manifest));
    assert_eq!(
        index["files"]["private.txt"]["sha256"],
        sha(b"ignored synthetic bytes\n")
    );
    assert_eq!(
        index["files"]["extra.txt"]["sha256"],
        sha(b"untracked bytes\n")
    );
    for path in ["manual", "missing.txt"] {
        let extra = [path.into()];
        assert_eq!(
            refusal(stage(
                &workspace,
                CaptureSelection {
                    include_paths: &[],
                    additional_paths: &extra,
                },
                || Ok(()),
            )),
            "SOURCE_ADDITIONAL_FILE_REQUIRED"
        );
    }
}
