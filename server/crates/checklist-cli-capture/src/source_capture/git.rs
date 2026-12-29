use super::paths::{Observation, refused, trusted_node};
use checklist_domain::source_capture::{
    MAX_GIT_STDERR_BYTES, MAX_GIT_STDOUT_BYTES, SourceLimitDetails, limit_error,
};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
};

mod sandbox;
mod wait;
use sandbox::{Sandbox, bind_to_parent};
use wait::wait_for_git;

const CANDIDATES: &[&str] = &["/opt/homebrew/bin/git", "/usr/local/bin/git", HOST_GIT];
const HOST_GIT: &str = "/usr/bin/git";

pub(super) struct Git {
    path: PathBuf,
    owner: u32,
    observation: Observation,
}

impl Git {
    pub(super) fn select() -> io::Result<Self> {
        // SAFETY: geteuid has no preconditions.
        let owner = unsafe { libc::geteuid() };
        for candidate in CANDIDATES {
            if let Ok(git) = Self::pin(candidate, owner) {
                return Ok(git);
            }
        }
        Err(refused("SOURCE_GIT_UNAVAILABLE"))
    }

    pub(super) fn host() -> io::Result<Self> {
        sandbox::abi().map_err(|_| refused("SOURCE_GIT_CONFINEMENT_UNAVAILABLE"))?;
        Self::pin(HOST_GIT, 0).map_err(|_| refused("SOURCE_GIT_UNAVAILABLE"))
    }

    fn pin(candidate: &str, owner: u32) -> io::Result<Self> {
        let (path, file) = trusted(Path::new(candidate), owner)?;
        Ok(Self {
            path,
            owner,
            observation: Observation::from(&file.metadata()?),
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn run(&self, root: &File, args: &[&str]) -> io::Result<Vec<u8>> {
        self.run_checked(root, args, false)
    }

    pub(super) fn run_literal(&self, root: &File, args: &[&str]) -> io::Result<Vec<u8>> {
        self.run_checked(root, args, true)
    }

    fn run_checked(&self, root: &File, args: &[&str], literal: bool) -> io::Result<Vec<u8>> {
        let output = self.execute(root, args, literal)?;
        if !output.status.success() || output.warned {
            return Err(refused("SOURCE_GIT_FAILED"));
        }
        Ok(output.stdout)
    }

    pub(super) fn has_index_entry(&self, root: &File, path: &str) -> io::Result<bool> {
        let spec = format!(":0:{path}");
        let out = self.execute(root, &["rev-parse", "--verify", "--quiet", &spec], false)?;
        if out.status.success() && !out.warned {
            return Ok(true);
        }
        if out.status.code() == Some(1) && out.stdout.is_empty() && !out.warned {
            return Ok(false);
        }
        Err(refused("SOURCE_GIT_FAILED"))
    }

    pub(super) fn head(&self, root: &File) -> io::Result<Option<String>> {
        let head = self.execute(
            root,
            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
            false,
        )?;
        if head.status.success() && !head.warned {
            let text = std::str::from_utf8(&head.stdout)
                .map_err(|_| refused("SOURCE_GIT_FAILED"))?
                .trim_end();
            if matches!(text.len(), 40 | 64)
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            {
                return Ok(Some(text.to_owned()));
            }
        } else if head.status.code() == Some(1)
            && head.stdout.is_empty()
            && !head.warned
            && self.unborn_head(root)?
        {
            return Ok(None);
        }
        Err(refused("SOURCE_GIT_FAILED"))
    }

    fn unborn_head(&self, root: &File) -> io::Result<bool> {
        let symbolic = self.run(root, &["symbolic-ref", "-q", "HEAD"])?;
        let reference = std::str::from_utf8(&symbolic)
            .map_err(|_| refused("SOURCE_GIT_FAILED"))?
            .trim_end();
        if !reference.starts_with("refs/heads/") {
            return Ok(false);
        }
        let refs = self.run(root, &["for-each-ref", "--format=%(refname)", reference])?;
        Ok(!refs
            .split(|byte| *byte == b'\n')
            .any(|name| name == reference.as_bytes()))
    }

    fn execute(&self, root: &File, args: &[&str], literal_pathspecs: bool) -> io::Result<Output> {
        let (resolved, executable) =
            trusted(&self.path, self.owner).map_err(|_| refused("SOURCE_GIT_UNTRUSTED"))?;
        if resolved != self.path || Observation::from(&executable.metadata()?) != self.observation {
            return Err(refused("SOURCE_GIT_UNTRUSTED"));
        }

        let sandbox = Sandbox::new(root, &executable)?;
        let child = self
            .command(root, args, literal_pathspecs, sandbox)
            .spawn()
            .map_err(|error| confinement("launch", error))?;
        let output = collect_output(child, args)?;
        if output.status.code().is_none() {
            return Err(refused("SOURCE_GIT_CONFINED"));
        }
        Ok(output)
    }

    fn command(
        &self,
        root: &File,
        args: &[&str],
        literal_pathspecs: bool,
        sandbox: Sandbox,
    ) -> Command {
        let root_fd = root.as_raw_fd();
        // SAFETY: getpid has no preconditions.
        let parent = unsafe { libc::getpid() };
        let mut command = Command::new(&self.path);
        command
            .env_clear()
            .envs([
                ("LC_ALL", "C"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_OPTIONAL_LOCKS", "0"),
                ("GIT_NO_LAZY_FETCH", "1"),
            ])
            .args([
                "--no-replace-objects", "--git-dir=.git", "--work-tree=.",
                "-c", "core.fsmonitor=false",
                "-c", "core.hooksPath=/dev/null",
                "-c", "core.untrackedCache=false",
            ]);
        if literal_pathspecs {
            command.arg("--literal-pathspecs");
        }
        command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // SAFETY: the callback only invokes prctl, getppid, fchdir and the Landlock syscall.
        unsafe {
            command.pre_exec(move || {
                bind_to_parent(parent)?;
                if libc::fchdir(root_fd) < 0 {
                    return Err(io::Error::last_os_error());
                }
                sandbox.restrict()
            });
        }

        command
    }
}

fn collect_output(mut child: Child, args: &[&str]) -> io::Result<Output> {
    let subcommand = args.first().copied().unwrap_or("git");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    thread::scope(|scope| {
        let stdout = scope.spawn(|| {
            bounded_read(stdout, MAX_GIT_STDOUT_BYTES, "git_stdout_bytes", subcommand)
        });
        let stderr = scope.spawn(|| {
            bounded_read(stderr, MAX_GIT_STDERR_BYTES, "git_stderr_bytes", subcommand)
        });
        let status = wait_for_git(&mut child);
        let stdout = stdout.join().map_err(|_| refused("SOURCE_GIT_FAILED"))??;
        let stderr = stderr.join().map_err(|_| refused("SOURCE_GIT_FAILED"))??;
        let status = status?;
        #[cfg(test)]
        if std::env::var_os("CHECKLIST_6D_SCRATCH").is_some()
            && (!status.success() || !stderr.is_empty())
        {
            eprintln!(
                "Synthetic Git {subcommand} exited {status}: {}",
                String::from_utf8_lossy(&stderr)
            );
        }
        Ok::<_, io::Error>(Output {
            status,
            stdout,
            warned: !stderr.is_empty(),
        })
    })
}

fn confinement(stage: &str, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("SOURCE_GIT_CONFINEMENT_UNAVAILABLE ({stage}: {error})"),
    )
}

struct Output {
    status: ExitStatus,
    stdout: Vec<u8>,
    warned: bool,
}

pub(super) fn bounded_read(
    reader: impl Read,
    limit: usize,
    dimension: &'static str,
    command: &str,
) -> io::Result<Vec<u8>> {
    let mut result = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut result)?;
    if result.len() > limit {
        return Err(limit_error(SourceLimitDetails::git_output(
            dimension,
            result.len() as u64,
            limit as u64,
            command,
        )));
    }
    Ok(result)
}

fn trusted(candidate: &Path, owner: u32) -> io::Result<(PathBuf, File)> {
    let mut path = candidate.to_owned();
    for _ in 0..32 {
        match inspect_git_path(&path, owner)? {
            Candidate::Executable(path, file) => return Ok((path, file)),
            Candidate::Redirect(next) => path = next,
        }
    }
    Err(refused("SOURCE_GIT_UNTRUSTED"))
}

enum Candidate {
    Executable(PathBuf, File),
    Redirect(PathBuf),
}

fn inspect_git_path(path: &Path, owner: u32) -> io::Result<Candidate> {
    let mut ancestor = PathBuf::from("/");
    let mut parts = path.components().skip(1).peekable();
    while let Some(component) = parts.next() {
        ancestor.push(component);
        let meta = fs::symlink_metadata(&ancestor)?;
        if meta.uid() != 0 && meta.uid() != owner {
            return Err(refused("SOURCE_GIT_UNTRUSTED"));
        }
        if meta.is_symlink() {
            let target = fs::read_link(&ancestor)?;
            ancestor.pop();
            ancestor.push(target);
            ancestor.extend(parts);
            return Ok(Candidate::Redirect(normalize_absolute(&ancestor)?));
        }
        if meta.mode() & 0o022 != 0 {
            return Err(refused("SOURCE_GIT_UNTRUSTED"));
        }
        if parts.peek().is_none() {
            return executable(ancestor, owner, meta.mode());
        }
        if !meta.is_dir() {
            break;
        }
    }
    Err(refused("SOURCE_GIT_UNTRUSTED"))
}

fn executable(path: PathBuf, owner: u32, mode: u32) -> io::Result<Candidate> {
    let file = trusted_node(&path, owner, libc::O_NONBLOCK)?;
    if file.metadata()?.is_file() && mode & 0o111 != 0 {
        return Ok(Candidate::Executable(path, file));
    }
    Err(refused("SOURCE_GIT_UNTRUSTED"))
}

fn normalize_absolute(path: &Path) -> io::Result<PathBuf> {
    use std::path::Component;
    let mut result = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::ParentDir if result.pop() => {}
            Component::ParentDir => return Err(refused("SOURCE_GIT_UNTRUSTED")),
            Component::Normal(segment) => result.push(segment),
            _ => {}
        }
    }
    Ok(result)
}
