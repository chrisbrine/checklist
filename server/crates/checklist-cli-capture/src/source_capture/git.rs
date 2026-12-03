use super::paths::{Observation, refused, trusted_node};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const CANDIDATES: &[&str] = &[
    "/opt/homebrew/bin/git",
    "/usr/local/bin/git",
    "/usr/bin/git",
];
const GIT_TIME: Duration = Duration::from_secs(60);
const MAX_OUTPUT: usize = 24 * 1024 * 1024;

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
            if let Ok((path, file)) = trusted(Path::new(candidate), owner) {
                return Ok(Self {
                    path,
                    owner,
                    observation: Observation::from(&file.metadata()?),
                });
            }
        }
        Err(refused("SOURCE_GIT_UNAVAILABLE"))
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn run(&self, root: &File, args: &[&str]) -> io::Result<Vec<u8>> {
        let output = self.execute(root, args)?;
        if !output.status.success() || output.warned {
            return Err(refused("SOURCE_GIT_FAILED"));
        }
        Ok(output.stdout)
    }

    pub(super) fn head(&self, root: &File) -> io::Result<Option<String>> {
        let head = self.execute(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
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

    fn execute(&self, root: &File, args: &[&str]) -> io::Result<Output> {
        let (resolved, executable) =
            trusted(&self.path, self.owner).map_err(|_| refused("SOURCE_GIT_UNTRUSTED"))?;
        if resolved != self.path || Observation::from(&executable.metadata()?) != self.observation {
            return Err(refused("SOURCE_GIT_UNTRUSTED"));
        }

        let sandbox = Filesystem::new(root, &executable)?;
        let child = self
            .command(root, args, sandbox)
            .spawn()
            .map_err(|error| confinement("launch", error))?;
        let output = collect_output(child, args)?;
        if output.status.code().is_none() {
            return Err(refused("SOURCE_GIT_CONFINED"));
        }
        Ok(output)
    }

    fn command(&self, root: &File, args: &[&str], sandbox: Filesystem) -> Command {
        let root_fd = root.as_raw_fd();
        let mut command = Command::new(&self.path);
        command
            .env_clear()
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .args([
                "--no-replace-objects",
                "--git-dir=.git",
                "--work-tree=.",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: the callback only invokes fchdir, prctl and the Landlock syscall.
        unsafe {
            command.pre_exec(move || {
                if libc::fchdir(root_fd) < 0 {
                    return Err(io::Error::last_os_error());
                }
                sandbox.restrict()
            });
        }

        command
    }
}

fn collect_output(mut child: Child, _args: &[&str]) -> io::Result<Output> {
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    thread::scope(|scope| {
        let stdout = scope.spawn(|| bounded_read(stdout, MAX_OUTPUT));
        let stderr = scope.spawn(|| bounded_read(stderr, 64 * 1024));
        let status = wait_for_git(&mut child);
        let stdout = stdout.join().map_err(|_| refused("SOURCE_GIT_FAILED"))??;
        let stderr = stderr.join().map_err(|_| refused("SOURCE_GIT_FAILED"))??;
        let status = status?;
        #[cfg(test)]
        if std::env::var_os("CHECKLIST_6D_SCRATCH").is_some()
            && (!status.success() || !stderr.is_empty())
        {
            eprintln!(
                "Synthetic Git {} exited {status}: {}",
                _args[0],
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

fn wait_for_git(child: &mut Child) -> io::Result<ExitStatus> {
    let deadline = Instant::now() + GIT_TIME;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(refused("SOURCE_GIT_FAILED"));
            }
        }
    }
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

fn bounded_read(reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut result = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut result)?;
    if result.len() > limit {
        return Err(refused("SOURCE_LIMIT_EXCEEDED"));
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

const EXECUTE: u64 = 1 << 0;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
// Landlock ABI 1 filesystem rights, including all write and removal rights then defined.
const V1_ACCESS: u64 = (1 << 13) - 1;
const REFER: u64 = 1 << 13;
const TRUNCATE: u64 = 1 << 14;

#[repr(C, packed)]
struct Rule {
    access: u64,
    parent_fd: i32,
}

struct Filesystem(File);

impl Filesystem {
    fn new(root: &File, executable: &File) -> io::Result<Self> {
        // SAFETY: version query takes a null attribute and a zero size.
        let version = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, 0, 0, 1) };
        if version < 0 {
            return Err(confinement("ABI probe", io::Error::last_os_error()));
        }
        if version < 3 {
            return Err(confinement(
                "ABI below 3",
                io::ErrorKind::Unsupported.into(),
            ));
        }
        let access = V1_ACCESS | REFER | TRUNCATE;
        // SAFETY: ABI 1–3 rulesets use the leading u64 for filesystem rights.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &access,
                size_of::<u64>(),
                0,
            )
        };
        if fd < 0 {
            return Err(confinement("ruleset", io::Error::last_os_error()));
        }
        // SAFETY: the kernel returned an owned ruleset descriptor.
        let sandbox = Self(unsafe { File::from_raw_fd(fd as i32) });
        sandbox.allow(root, READ_FILE | READ_DIR)?;
        sandbox.allow(executable, EXECUTE | READ_FILE)?;
        sandbox.allow_runtime()?;
        sandbox.allow_discard()?;
        Ok(sandbox)
    }

    fn allow_runtime(&self) -> io::Result<()> {
        // execve also opens Git's ELF interpreter for execution. Keep that
        // permission on trusted loader files, never on a library directory.
        let loaders: &[&str] = match std::env::consts::ARCH {
            "x86_64" => &["/lib64/ld-linux-x86-64.so.2", "/lib/ld-musl-x86_64.so.1"],
            "aarch64" => &["/lib/ld-linux-aarch64.so.1", "/lib/ld-musl-aarch64.so.1"],
            _ => &[],
        };
        for path in loaders {
            if let Ok((_, loader)) = trusted(Path::new(path), 0) {
                self.allow(&loader, EXECUTE | READ_FILE)?;
            }
        }
        for path in [
            "/usr/lib",
            "/usr/lib64",
            "/lib",
            "/lib64",
            "/etc/ld.so.cache",
        ] {
            self.allow_library(path)?;
        }
        Ok(())
    }

    fn allow_library(&self, path: &str) -> io::Result<()> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let access = if file.metadata()?.is_dir() {
            READ_FILE | READ_DIR
        } else {
            READ_FILE
        };
        self.allow(&file, access)
    }

    fn allow_discard(&self) -> io::Result<()> {
        // Git even opens the null device read/write when it already has stdio.
        // Give that permission only to the kernel's exact discard device.
        let discard = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open("/dev/null")?;
        let device = discard.metadata()?;
        if device.mode() & libc::S_IFMT != libc::S_IFCHR || device.rdev() != libc::makedev(1, 3) {
            return Err(confinement(
                "null device",
                io::ErrorKind::InvalidData.into(),
            ));
        }
        self.allow(&discard, READ_FILE | WRITE_FILE)
    }

    fn allow(&self, file: &File, access: u64) -> io::Result<()> {
        let rule = Rule {
            access,
            parent_fd: file.as_raw_fd(),
        };
        // SAFETY: the layout and descriptor ownership match LANDLOCK_RULE_PATH_BENEATH.
        let result =
            unsafe { libc::syscall(libc::SYS_landlock_add_rule, self.0.as_raw_fd(), 1, &rule, 0) };
        if result < 0 {
            return Err(confinement("rule", io::Error::last_os_error()));
        }
        Ok(())
    }

    fn restrict(&self) -> io::Result<()> {
        // SAFETY: both calls act on the forked child and use a live ruleset descriptor.
        let result = unsafe {
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
                && libc::syscall(libc::SYS_landlock_restrict_self, self.0.as_raw_fd(), 0) == 0
        };
        if !result {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
