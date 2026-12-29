//! Enumerate one complete, reproducible Git catalog from the pinned workspace.

use super::*;

pub(super) fn scan(
    root: &File,
    git: &Git,
    additional: &[String],
    destination: &mut ArchiveWriter<impl Write>,
) -> io::Result<Catalog> {
    scan_with_untracked(root, git, additional, destination).map(|(catalog, _)| catalog)
}

pub(super) fn scan_with_untracked(
    root: &File,
    git: &Git,
    additional: &[String],
    destination: &mut ArchiveWriter<impl Write>,
) -> io::Result<(Catalog, Vec<String>)> {
    let index_sha256 = git_boundary(root, git)?;
    let base_revision = git.head(root)?;
    let (mut paths, untracked) = inventory(root, git, base_revision.as_deref())?;
    let mut additional_paths = BTreeSet::new();
    for path in additional {
        paths.insert(path.clone(), false);
        additional_paths.insert(path.clone());
    }
    if paths.len() > MAX_FILES {
        return Err(refused("SOURCE_LIMIT_EXCEEDED"));
    }
    let files = paths
        .into_iter()
        .map(|(path, may_be_deleted)| {
            let entry = capture_entry(root, &path, may_be_deleted, destination)
                .map_err(|error| selection_error(error, additional_paths.contains(&path)))?;
            Ok((path, entry))
        })
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    let catalog = Catalog {
        base_revision,
        index_sha256,
        additional_paths: additional_paths.into_iter().collect(),
        files,
    };
    Ok((catalog, untracked))
}

fn selection_error(error: io::Error, explicit: bool) -> io::Error {
    if explicit
        && (error.kind() == io::ErrorKind::NotFound
            || error.to_string() == "SOURCE_UNSUPPORTED_ENTRY")
    {
        return refused("SOURCE_ADDITIONAL_FILE_REQUIRED");
    }
    error
}

fn inventory(
    root: &File,
    git: &Git,
    base_revision: Option<&str>,
) -> io::Result<(BTreeMap<String, bool>, Vec<String>)> {
    let mut paths = BTreeMap::new();
    if let Some(base) = base_revision {
        let tree = git.run(root, &["ls-tree", "-rz", base])?;
        tracked(root, &mut paths, &tree, false)?;
    }
    let index = git.run(root, &["ls-files", "--stage", "-z"])?;
    tracked(root, &mut paths, &index, true)?;
    let untracked = git.run(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    insert_untracked(root, &mut paths, records(&untracked)?)?;
    let untracked_paths = paths
        .iter()
        .filter(|(_, is_tracked)| !*is_tracked)
        .map(|(path, _)| path.clone())
        .collect();
    Ok((paths, untracked_paths))
}
