//! Match Git's reciprocal linked-worktree pointers inside the provider's root.

use super::{
    Cwd, Directory, Identity, Issuer, WORKSPACE_BENEATH, Workspace, child_path, contained, peer,
};
use checklist_cli_codex_rollout::clean_absolute;
use std::{
    fs::File,
    io::Read,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::fs::MetadataExt,
    },
    path::Path,
};

const MAX_DEPTH: usize = 64;
const MAX_GITFILE: u64 = 4096;

pub(super) fn resolve(cwd: &Cwd, issuer: &Issuer) -> Option<Workspace> {
    if !clean_absolute(&cwd.dir.path) {
        return None;
    }
    Path::new(&cwd.dir.path)
        .ancestors()
        .take(MAX_DEPTH)
        .filter_map(Path::to_str)
        .find_map(|checkout| {
            let dir = contained::open_dir(&cwd.root, checkout).ok()?;
            verify(cwd, issuer, checkout, dir.as_fd())
        })
}

pub(super) fn verify(
    cwd: &Cwd,
    issuer: &Issuer,
    checkout: &str,
    dir: BorrowedFd<'_>,
) -> Option<Workspace> {
    let checkout_id = peer::identity(dir.as_raw_fd()).ok()?;
    let (gitfile, content, gitfile_id) = checkout_pointer(dir)?;
    let target = content.strip_prefix("gitdir: ")?.strip_suffix('\n')?;
    let approved = approved_root(issuer, target)?;
    let approved_dir = contained::open_dir(&cwd.root, approved).ok()?;
    let approved_id = peer::identity(approved_dir.as_raw_fd()).ok()?;
    let relative_target = child_path(approved, target)?;
    verify_backlink(&cwd.root, approved_dir.as_fd(), relative_target, gitfile_id)?;
    drop(gitfile);
    cwd.verify_cwd(dir, child_path(checkout, &cwd.dir.path).unwrap_or("."))?;
    let observed = Directory {
        path: checkout.to_owned(),
        identity: checkout_id,
    };
    Some(Workspace::new(
        cwd,
        (approved, approved_id),
        Some(observed),
        true,
    ))
}

fn checkout_pointer(dir: BorrowedFd<'_>) -> Option<(File, String, Identity)> {
    let mut file = File::from(
        contained::open_at(
            dir,
            ".git",
            libc::O_RDONLY | libc::O_NONBLOCK,
            WORKSPACE_BENEATH,
        )
        .ok()?,
    );
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let content = read_pointer(&mut file)?;
    Some((file, content, (meta.dev(), meta.ino())))
}

fn approved_root<'a>(issuer: &'a Issuer, target: &str) -> Option<&'a str> {
    if !clean_absolute(target) {
        return None;
    }
    let (root, name) = target.rsplit_once("/.git/worktrees/")?;
    if name.contains('/') {
        return None;
    }
    issuer
        .workspaces
        .iter()
        .find(|path| path.as_str() == root)
        .map(String::as_str)
}

fn verify_backlink(
    root: &Path,
    approved: BorrowedFd<'_>,
    target: &str,
    gitfile: Identity,
) -> Option<()> {
    let resolve = WORKSPACE_BENEATH & !libc::RESOLVE_NO_XDEV;
    let pin =
        contained::open_at(approved, &format!("{target}/gitdir"), libc::O_PATH, resolve).ok()?;
    let mut back_file = contained::read_regular_pin(pin).ok()?;
    let back_path = read_pointer(&mut back_file)?;
    let back_path = back_path.trim();
    if !clean_absolute(back_path) {
        return None;
    }
    let back = contained::open_regular(root, back_path)
        .ok()?
        .metadata()
        .ok()?;
    ((back.dev(), back.ino()) == gitfile).then_some(())
}

fn read_pointer(file: &mut File) -> Option<String> {
    let mut text = String::new();
    file.by_ref()
        .take(MAX_GITFILE + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= MAX_GITFILE).then_some(text)
}
