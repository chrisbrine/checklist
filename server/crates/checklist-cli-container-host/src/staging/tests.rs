use super::*;

const WORKSPACE: &str = "/workspaces/demo";

fn code(result: io::Result<impl std::fmt::Debug>) -> String {
    result.unwrap_err().to_string()
}

#[test]
fn selector_keeps_relative_and_inside_absolute_paths() {
    assert_eq!(selector(WORKSPACE, "notes.txt").unwrap(), "notes.txt");
    assert_eq!(selector(WORKSPACE, "art/icon.png").unwrap(), "art/icon.png");
    let inside = selector(WORKSPACE, "/workspaces/demo/art/icon.png").unwrap();
    assert_eq!(inside, "art/icon.png");
    let trailing = selector("/workspaces/demo/", "/workspaces/demo/a").unwrap();
    assert_eq!(trailing, "a");
}

#[test]
fn selector_refuses_parent_parts_and_paths_outside_the_workspace() {
    for path in [
        "../secret",
        "art/../../secret",
        "/workspaces/demo/../other/file",
        "/workspaces/other/file",
        "/workspaces/demo-two/file",
        "/workspaces/demo",
        "/etc/shadow",
        "",
        ".",
        "a//b",
        "a/./b",
        ".git/config",
        "sub/.GIT/HEAD",
        "a\\b",
        "c:file",
        "new\nline",
    ] {
        assert_eq!(
            code(selector(WORKSPACE, path)),
            "SOURCE_PATH_OUTSIDE_SCOPE",
            "{path:?}"
        );
    }
    let long = "a".repeat(1025);
    assert_eq!(
        code(selector(WORKSPACE, &long)),
        "SOURCE_PATH_OUTSIDE_SCOPE"
    );
}

#[test]
fn container_staging_requires_exact_nonroot_real_effective_and_saved_credentials() {
    let user = (1000, 1000);
    for ids in [
        [(0, 1000); 3],
        [(1000, 0); 3],
        [(1001, 1000); 3],
        [(1000, 1000), (0, 1000), (1000, 1000)],
        [(1000, 1000), (1000, 1000), (0, 0)],
        [(1000, 1001), (1000, 1000), (1000, 1000)],
    ] {
        assert_eq!(
            code(credentials_match(user, ids)),
            "FILE_ACCESS_REQUIRED",
            "{ids:?}"
        );
    }
    assert_eq!(
        code(credentials_match((0, 0), [(0, 0); 3])),
        "FILE_ACCESS_REQUIRED"
    );
    assert_eq!(
        code(credentials_match((1000, 0), [(1000, 0); 3])),
        "FILE_ACCESS_REQUIRED"
    );
    credentials_match(user, [user; 3]).unwrap();
}

const CLEAN: &str = "Name:\tchecklist\nUid:\t1000\t1000\t1000\t1000\nCapInh:\t0000000000000000\n\
CapPrm:\t0000000000000000\nCapEff:\t0000000000000000\nCapBnd:\t00000000002000c4\n\
CapAmb:\t0000000000000000\n";

#[test]
fn a_clean_drop_has_no_capabilities_and_only_the_user_group() {
    dropped_cleanly(CLEAN, &[1000], 1000).unwrap();
}

#[test]
fn a_drop_that_keeps_a_capability_or_another_group_is_refused() {
    let kept = |name: &str| {
        CLEAN.replace(
            &format!("{name}:\t0000000000000000"),
            &format!("{name}:\t0000000000000080"),
        )
    };
    for status in [
        kept("CapPrm"),
        kept("CapEff"),
        kept("CapAmb"),
        CLEAN.replace("CapEff:\t0000000000000000\n", ""),
        format!("{CLEAN}CapAmb:\t0000000000000000\n"),
        CLEAN.replace("CapPrm:\t0000000000000000", "CapPrm:\tzz"),
    ] {
        assert_eq!(
            code(dropped_cleanly(&status, &[1000], 1000)),
            "FILE_ACCESS_REQUIRED",
            "{status}"
        );
    }
    for groups in [&[][..], &[0], &[1000, 0], &[1001], &[1000, 1000]] {
        assert_eq!(
            code(dropped_cleanly(CLEAN, groups, 1000)),
            "FILE_ACCESS_REQUIRED",
            "{groups:?}"
        );
    }
}
