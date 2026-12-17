use std::path::Path;

use checklist_quality_sql::{SourceFile, audit, write_catalog as write_sql_catalog};

use crate::tree::Tree;
use crate::{Finding, Result};

fn source_files(tree: &Tree) -> Vec<SourceFile<'_>> {
    tree.files
        .iter()
        .map(|(path, source)| SourceFile {
            path: path.as_str(),
            text: source.text.as_str(),
            test_only: source.test_only,
        })
        .collect()
}

pub(crate) fn findings(root: &Path, tree: &Tree) -> Result<Vec<Finding>> {
    let files = source_files(tree);
    let issues = audit(root, &files)?;
    Ok(issues
        .into_iter()
        .map(|issue| {
            let finding = Finding::new(issue.rule, issue.subject, 1, 0);
            match issue.location {
                Some((path, line)) => finding.at(&path, line),
                None => finding,
            }
        })
        .collect())
}

pub(crate) fn write_catalog(root: &Path, tree: &Tree) -> Result<(usize, usize)> {
    let files = source_files(tree);
    write_sql_catalog(root, &files)
}
