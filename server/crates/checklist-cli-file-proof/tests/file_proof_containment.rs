mod common;
#[cfg(windows)]
#[path = "common/links.rs"]
mod links;

use checklist_cli_file_proof::{EntryKind, HashLimits, ProofError, verify_reference_save};
use common::{WorkspaceEnv, sign_entry};
#[cfg(windows)]
use links::create_dir_link;
#[cfg(unix)]
use std::{ffi::CString, os::unix::fs::symlink};
use std::{fs, path::Path};

const CANARY: &str = "CANARY_CONTAINMENT_ROOT_926";
const NOW: i64 = 1_766_800_000;

fn expect_err(fx: &WorkspaceEnv, target: &Path, kind: EntryKind, expected: ProofError) {
    let req = fx.request(kind);
    let err = sign_entry(
        &fx.workspace,
        target,
        &req,
        &fx.attestor,
        NOW,
        HashLimits::default(),
    )
    .err()
    .unwrap();
    assert_eq!(err, expected, "target {target:?}");
    assert!(!err.to_string().contains(CANARY));
}

#[test]
fn hashes_workspace_root_directory_only_on_exact_path_and_refuses_root_as_file() {
    let fx = WorkspaceEnv::new("root-dir", CANARY);
    fs::write(fx.workspace.join("a.txt"), b"root-content").unwrap();
    fs::create_dir_all(fx.workspace.join("sub")).unwrap();
    fs::write(fx.workspace.join("sub/b.txt"), b"child").unwrap();

    let req = fx.request(EntryKind::Directory);
    let signed = sign_entry(
        &fx.workspace,
        &fx.workspace,
        &req,
        &fx.attestor,
        NOW,
        HashLimits::default(),
    )
    .unwrap();
    assert_eq!(signed.file.kind, EntryKind::Directory);
    assert_eq!(signed.file.name, CANARY);
    assert_eq!(signed.file.size, 17);
    verify_reference_save(&signed, &req, &fx.attestor.public_key(), NOW).unwrap();
    assert!(
        !serde_json::to_string(&signed)
            .unwrap()
            .contains(&fx.workspace.display().to_string())
    );

    expect_err(
        &fx,
        &fx.workspace,
        EntryKind::File,
        ProofError::UnsupportedKind,
    );
}

#[test]
fn refuses_empty_dot_double_slash_trailing_slash_nul_and_fifo_entries() {
    let fx = WorkspaceEnv::new("segments", CANARY);
    fs::create_dir_all(fx.workspace.join("sub")).unwrap();
    fs::write(fx.workspace.join("note.txt"), b"x").unwrap();
    fs::write(fx.workspace.join("sub/note.txt"), b"y").unwrap();

    let trailing_root = format!("{}/", fx.workspace.display());
    for raw in [
        "",
        ".",
        "./note.txt",
        "sub/./note.txt",
        "sub//note.txt",
        "sub/",
        &trailing_root,
        "sub\0note.txt",
    ] {
        let p = Path::new(raw);
        expect_err(&fx, p, EntryKind::File, ProofError::OutsideWorkspace);
        expect_err(&fx, p, EntryKind::Directory, ProofError::OutsideWorkspace);
    }

    #[cfg(unix)]
    {
        let fifo = fx.workspace.join("named.fifo");
        let cfifo = CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: valid NUL-terminated path in temp workspace.
        assert_eq!(unsafe { libc::mkfifo(cfifo.as_ptr(), 0o600) }, 0);
        expect_err(&fx, &fifo, EntryKind::File, ProofError::UnsupportedKind);
        expect_err(
            &fx,
            &fifo,
            EntryKind::Directory,
            ProofError::UnsupportedKind,
        );
    }
}

#[test]
fn enforces_max_dir_entries_cap_incrementally_and_nested_symlinks() {
    let fx = WorkspaceEnv::new("limits", CANARY);
    let tree = fx.workspace.join("tree");
    fs::create_dir_all(tree.join("inner")).unwrap();
    fs::write(tree.join("a.txt"), b"a").unwrap();
    fs::write(tree.join("b.txt"), b"b").unwrap();
    fs::write(tree.join("inner/c.txt"), b"c").unwrap();
    fs::write(tree.join("inner/d.txt"), b"d").unwrap();

    let req = fx.request(EntryKind::Directory);
    let tight = HashLimits {
        max_dir_entries: 4,
        ..HashLimits::default()
    };
    assert_eq!(
        sign_entry(&fx.workspace, &tree, &req, &fx.attestor, NOW, tight).err(),
        Some(ProofError::TooLarge)
    );
    let exact = HashLimits {
        max_dir_entries: 5,
        ..HashLimits::default()
    };
    assert_eq!(
        sign_entry(&fx.workspace, &tree, &req, &fx.attestor, NOW, exact)
            .unwrap()
            .file
            .size,
        4
    );

    let secret = fx.outside.join("nested-secret.txt");
    fs::write(&secret, b"nope").unwrap();
    #[cfg(unix)]
    symlink(&secret, tree.join("inner/escape.txt")).unwrap();
    #[cfg(windows)]
    create_dir_link(&fx.outside, &tree.join("inner").join("escape-dir"));
    expect_err(&fx, &tree, EntryKind::Directory, ProofError::SymlinkEscape);
    #[cfg(windows)]
    let _ = fs::remove_dir(tree.join("inner").join("escape-dir"));
}
