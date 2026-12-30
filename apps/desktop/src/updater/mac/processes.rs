//! A process can use a transaction between file reads. Inspect absolute command
//! arguments as well as lsof, keeping all process text local to this scan.
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashSet,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) fn check(work: &Path) -> Result<()> {
    let output = Command::new("/bin/ps")
        .args(["-axww", "-o", "pid=,command="])
        .output()?;
    ensure!(
        output.status.success() && output.stderr.is_empty(),
        "process inspection failed"
    );
    let commands = std::str::from_utf8(&output.stdout).context("unreadable process list")?;
    check_commands(work, commands, std::process::id())
}

fn check_commands(work: &Path, commands: &str, own: u32) -> Result<()> {
    let canonical = work.canonicalize()?;
    let mut paths = HashSet::new();
    let mut saw_self = false;
    for line in commands.lines() {
        let (pid, text) = line
            .trim_start()
            .split_once(' ')
            .context("missing process command")?;
        if pid.parse::<u32>()? == own {
            saw_self = true;
            continue;
        }
        collect(text, work, &canonical, &mut paths)?;
    }
    ensure!(saw_self, "incomplete process list");
    for path in paths {
        ensure!(
            !resolve(&path)?.starts_with(&canonical),
            "process uses transaction path"
        );
    }
    Ok(())
}

fn mentions(line: &str, work: &Path) -> Result<bool> {
    let path = work.to_str().context("unreadable transaction path")?;
    Ok(line.match_indices(path).any(|(i, _)| {
        let rest = &line[i + path.len()..];
        rest.is_empty() || rest.starts_with(['/', ' ', '\t', '\'', '"'])
    }))
}

fn argument(word: &str) -> &str {
    if word.starts_with('-')
        && let Some((_, value)) = word.split_once('=')
    {
        return value;
    }
    word
}

// Resolve aliases even for arguments naming a future file. Keep unreadable
// system paths as observed, as resolved_process_paths does for EACCES.
pub(super) fn resolve(path: &Path) -> Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for part in path.components() {
        if part == std::path::Component::ParentDir {
            resolved.pop();
            continue;
        }
        resolved.push(part);
        match resolved.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => resolved = resolved.canonicalize()?,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::NotADirectory
                ) => {}
            Err(e) => return Err(e.into()),
            _ => (),
        }
    }
    Ok(resolved)
}

fn words(line: &str) -> Vec<String> {
    let mut split = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, ' ' | '\t' | '\r' | '\n') if !word.is_empty() => {
                split.push(std::mem::take(&mut word))
            }
            (None, ' ' | '\t' | '\r' | '\n') => (),
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), _) if q == c => quote = None,
            (None | Some('"'), '\\') => {
                let Some(next) = chars.next() else {
                    return fallback(line);
                };
                escape(&mut word, next, quote.is_some());
            }
            _ => word.push(c),
        }
    }
    if quote.is_some() {
        return fallback(line);
    }
    if !word.is_empty() {
        split.push(word);
    }
    split
}

fn fallback(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_owned).collect()
}

fn collect(text: &str, work: &Path, canonical: &Path, paths: &mut HashSet<PathBuf>) -> Result<()> {
    // ps can flatten unquoted arguments containing spaces. Keep a literal
    // check for the complete transaction path in addition to parsed words.
    ensure!(
        !mentions(text, work)? && !mentions(text, canonical)?,
        "transaction in process arguments"
    );
    for word in words(text) {
        let value = argument(&word);
        if value.starts_with('/') {
            paths.insert(PathBuf::from(value));
        }
    }
    Ok(())
}

fn escape(word: &mut String, next: char, quoted: bool) {
    if quoted && !matches!(next, '\\' | '"') {
        word.push('\\');
    }
    word.push(next);
}

#[cfg(test)]
mod tests {
    use super::check_commands;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn arguments_include_aliases_missing_children_and_quoted_paths() {
        let root = crate::state::profile(true).unwrap();
        let work = root.join("transaction");
        fs::create_dir_all(&work).unwrap();
        let alias = root.join("reader alias");
        symlink(&work, &alias).unwrap();
        let check = |arg: &str| {
            check_commands(
                &work,
                &format!(" 23 updater {}\n 42 reader {arg}", work.display()),
                23,
            )
        };
        assert!(check(&format!("--input='{}'/future.bin", alias.display())).is_err());
        assert!(check(&format!("{}\\ alias", root.join("reader").display())).is_err());
        assert!(check(&format!("{}-other/file", work.display())).is_ok());
        assert!(check_commands(&work, "42 reader /", 23).is_err());
        assert!(check_commands(&work, "23 updater\nmalformed", 23).is_err());
    }
}
