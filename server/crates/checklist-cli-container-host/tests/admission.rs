//! Which shims the host admits, on a fake `/proc`, and which holders of their stdio it refuses.
#![cfg(unix)]

use checklist_cli_container_host::{
    Refusal,
    admission::{Admission, Link, Policy, ProviderKind, admit},
    container::{LiveContainer, resolve},
    procfs::Process,
};
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
};

const CLAUDE: &str = "/usr/local/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe";
const PROVIDERS: &[(&str, ProviderKind)] = &[(CLAUDE, ProviderKind::Claude)];
/// The container's processes in these tests, and the host (PID 1, no descriptors).
const SCOPE: &[i32] = &[1, 40, 41, 50, 60];

fn pipe(admission: &Admission<'_>, root: &Path, scope: &[i32]) -> Result<(), Refusal> {
    admission.verify_links(root, scope, &[Link::Pipe("pipe:[9]".into())], 1)
}

fn socket(
    admission: &Admission<'_>,
    root: &Path,
    (local, peer): (&str, &str),
) -> Result<(), Refusal> {
    let link = Link::Socket {
        local: local.into(),
        peer: peer.into(),
    };
    admission.verify_links(root, SCOPE, &[link], 1)
}

struct FakeProc {
    root: PathBuf,
    shims: Vec<(u64, u64)>,
    live: Vec<LiveContainer>,
}

impl FakeProc {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("cl-container-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let shim_file = root.join("checklist");
        fs::write(&shim_file, b"shim").unwrap();
        let metadata = fs::metadata(&shim_file).unwrap();
        let live = vec![LiveContainer {
            name: "agent-claude-1".into(),
            id: "c".repeat(64),
            pid_namespace: "pid:[700]".into(),
            mount_namespace: "mnt:[701]".into(),
            net_namespace: "net:[702]".into(),
        }];
        let fake = Self {
            root,
            shims: vec![(metadata.dev(), metadata.ino())],
            live,
        };
        fake.process(40, 1, CLAUDE, 1000);
        fake.process(41, 40, shim_file.to_str().unwrap(), 1000);
        fake
    }

    fn process(&self, pid: i32, ppid: i32, exe: &str, uid: u32) {
        let dir = self.root.join(pid.to_string());
        fs::create_dir_all(dir.join("ns")).unwrap();
        fs::create_dir_all(dir.join(format!("task/{pid}/fd"))).unwrap();
        let stat = format!("{pid} (p) S {ppid} 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {pid}9 1 1");
        fs::write(dir.join("stat"), stat).unwrap();
        fs::write(
            dir.join("status"),
            format!("Name:\tp\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nGid:\t1000\t1000\t1000\t1000\n"),
        )
        .unwrap();
        let scope = format!("0::/system.slice/docker-{}.scope\n", "c".repeat(64));
        fs::write(dir.join("cgroup"), scope).unwrap();
        symlink("pid:[700]", dir.join("ns/pid")).unwrap();
        symlink("mnt:[701]", dir.join("ns/mnt")).unwrap();
        symlink(exe, dir.join("exe")).unwrap();
    }

    fn hold(&self, pid: i32, fd: u32, link: &str) {
        symlink(link, self.root.join(format!("{pid}/task/{pid}/fd/{fd}"))).unwrap();
    }

    fn admit(&self, pid: i32) -> Result<Admission<'_>, Refusal> {
        let policy = Policy {
            uid: 1000,
            gid: 1000,
            shims: &self.shims,
            providers: PROVIDERS,
        };
        admit(&self.root, &policy, &self.live, pid)
    }

    fn admit_ancestor(&self, pid: i32) -> Result<Admission<'_>, Refusal> {
        let policy = Policy {
            uid: 1000,
            gid: 1000,
            shims: &self.shims,
            providers: PROVIDERS,
        };
        policy.admit_ancestor(&self.root, &self.live, pid)
    }
}

impl Drop for FakeProc {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn admits_a_shim_whose_parent_is_a_provider_in_the_same_container() {
    let fake = FakeProc::new();
    let admission = fake.admit(41).unwrap();
    assert_eq!(admission.provider, ProviderKind::Claude);
    assert_eq!(admission.container.name, "agent-claude-1");
    assert_eq!(admission.parent.0, 40);
    fake.hold(40, 1, "pipe:[9]");
    fake.hold(41, 0, "pipe:[9]");
    assert_eq!(pipe(&admission, &fake.root, SCOPE), Ok(()));
}

#[test]
fn refuses_unapproved_real_or_effective_provider_ids() {
    let fake = FakeProc::new();
    assert!(fake.admit(41).is_ok());
    for changed in 0..4 {
        let mut ids = [1000; 4];
        ids[changed] = 1001;
        let [uid, euid, gid, egid] = ids;
        let status = format!("Uid:\t{uid}\t{euid}\t1000\t1000\nGid:\t{gid}\t{egid}\t1000\t1000\n");
        fs::write(fake.root.join("40/status"), status).unwrap();
        assert_eq!(fake.admit(41), Err(Refusal::UnknownProcess));
    }
}

#[test]
fn refuses_an_unknown_container_and_other_namespaces() {
    let fake = FakeProc::new();
    fs::write(
        fake.root.join("41/cgroup"),
        "0::/system.slice/sshd.service\n",
    )
    .unwrap();
    assert_eq!(fake.admit(41), Err(Refusal::UnknownContainer));
    let fake = FakeProc::new();
    fs::remove_file(fake.root.join("41/ns/pid")).unwrap();
    symlink("pid:[999]", fake.root.join("41/ns/pid")).unwrap();
    assert_eq!(fake.admit(41), Err(Refusal::WrongContainer));
}

#[test]
fn refuses_a_same_uid_provider_in_a_different_admitted_container() {
    let mut fake = FakeProc::new();
    let mut other = fake.live[0].clone();
    other.name = "agent-claude-2".into();
    other.id = "d".repeat(64);
    other.pid_namespace = "pid:[800]".into();
    other.mount_namespace = "mnt:[801]".into();
    for (kind, namespace) in [
        ("pid", &other.pid_namespace),
        ("mnt", &other.mount_namespace),
    ] {
        let link = fake.root.join(format!("40/ns/{kind}"));
        fs::remove_file(&link).unwrap();
        symlink(namespace, link).unwrap();
    }
    fs::write(
        fake.root.join("40/cgroup"),
        format!("0::/system.slice/docker-{}.scope\n", other.id),
    )
    .unwrap();
    fake.live.push(other.clone());
    assert_eq!(
        resolve(&Process::new(&fake.root, 40), &fake.live),
        Ok(&other)
    );
    assert_eq!(fake.admit(41), Err(Refusal::UnknownProcess));
}

#[test]
fn refuses_a_wrong_user_and_a_copied_shim() {
    let fake = FakeProc::new();
    fake.process(60, 40, CLAUDE, 0);
    assert_eq!(fake.admit(60), Err(Refusal::WrongUser));
    let copy = fake.root.join("copy");
    fs::write(&copy, b"shim").unwrap();
    fake.process(61, 40, copy.to_str().unwrap(), 1000);
    assert_eq!(fake.admit(61), Err(Refusal::UnknownShim));
}

/// A release renames the shim file to the previous name and installs a new file. A shim
/// that still runs the old file admits only through the previous entry.
#[test]
fn a_previous_shim_admits_only_through_its_entry() {
    let mut fake = FakeProc::new();
    let (previous, other) = (
        fake.root.join("checklist.previous"),
        fake.root.join("other"),
    );
    fs::write(&previous, b"old shim").unwrap();
    fs::write(&other, b"third shim").unwrap();
    fake.process(61, 40, previous.to_str().unwrap(), 1000);
    fake.process(62, 40, other.to_str().unwrap(), 1000);
    assert_eq!(fake.admit(61), Err(Refusal::UnknownShim));
    let metadata = fs::metadata(&previous).unwrap();
    fake.shims.push((metadata.dev(), metadata.ino()));
    assert!(fake.admit(61).is_ok());
    assert!(fake.admit(41).is_ok());
    assert_eq!(fake.admit(62), Err(Refusal::UnknownShim));
}

#[test]
fn refuses_a_shim_whose_parent_is_not_a_provider() {
    let fake = FakeProc::new();
    fake.process(50, 1, "/usr/bin/bash", 1000);
    let shim = fake.root.join("checklist");
    fake.process(51, 50, shim.to_str().unwrap(), 1000);
    assert_eq!(fake.admit(51), Err(Refusal::UnknownProcess));
}

#[test]
fn refuses_an_extra_pipe_holder_and_a_missing_provider_holder() {
    let fake = FakeProc::new();
    let admission = fake.admit(41).unwrap();
    fake.hold(41, 0, "pipe:[9]");
    assert_eq!(
        pipe(&admission, &fake.root, SCOPE),
        Err(Refusal::ExtraHolder)
    );
    fake.hold(40, 1, "pipe:[9]");
    fake.process(50, 1, "/usr/bin/bash", 1000);
    fake.hold(50, 3, "pipe:[9]");
    assert_eq!(
        pipe(&admission, &fake.root, SCOPE),
        Err(Refusal::ExtraHolder)
    );
}

#[test]
fn recheck_refuses_a_reused_provider_pid() {
    let fake = FakeProc::new();
    let admission = fake.admit(41).unwrap();
    let stat = "40 (p) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 999999 1 1";
    fs::write(fake.root.join("40/stat"), stat).unwrap();
    assert_eq!(admission.recheck(&fake.root), Err(Refusal::UnknownProcess));
}

#[test]
fn a_socket_peer_must_be_held_by_the_provider_alone() {
    let fake = FakeProc::new();
    let admission = fake.admit(41).unwrap();
    let links = ("socket:[7]", "socket:[8]");
    fake.hold(41, 0, links.0);
    assert_eq!(
        socket(&admission, &fake.root, links),
        Err(Refusal::ExtraHolder),
        "the provider does not hold the peer"
    );
    fake.hold(40, 5, links.1);
    assert_eq!(socket(&admission, &fake.root, links), Ok(()));
    fake.process(50, 1, "/usr/bin/bash", 1000);
    fake.hold(50, 3, links.1);
    assert_eq!(
        socket(&admission, &fake.root, links),
        Err(Refusal::ExtraHolder),
        "another process holds the peer"
    );
    fake.process(60, 1, "/usr/bin/bash", 1000);
    fake.hold(60, 3, links.0);
    let only_local = ("socket:[7]", "socket:[9]");
    fake.hold(40, 6, only_local.1);
    assert_eq!(
        socket(&admission, &fake.root, only_local),
        Err(Refusal::ExtraHolder),
        "another process holds the shim's socket"
    );
}

#[test]
fn one_pass_reads_only_the_scope_and_finds_every_link() {
    let fake = FakeProc::new();
    let admission = fake.admit(41).unwrap();
    fake.hold(40, 1, "pipe:[9]");
    fake.hold(41, 0, "socket:[7]");
    fake.hold(40, 5, "socket:[8]");
    fake.process(70, 1, "/usr/bin/bash", 1000);
    fake.hold(70, 3, "pipe:[9]");
    let links = [
        Link::Pipe("pipe:[9]".into()),
        Link::Socket {
            local: "socket:[7]".into(),
            peer: "socket:[8]".into(),
        },
    ];
    let check = |scope: &[i32]| admission.verify_links(&fake.root, scope, &links, 1);
    assert_eq!(
        check(SCOPE),
        Ok(()),
        "a holder outside the scope is not read"
    );
    assert_eq!(check(&[1, 40, 41, 70]), Err(Refusal::ExtraHolder));
    assert_eq!(
        pipe(&admission, &fake.root, &[1, 41]),
        Err(Refusal::ExtraHolder)
    );
}

#[test]
fn admit_ancestor_admits_shell_child_of_provider_and_refuses_orphan_wrong_uid_or_deep_chain() {
    let fake = FakeProc::new();
    let shim = fake.root.join("checklist");
    let shim_str = shim.to_str().unwrap();

    // shim (52) -> bash (51) -> claude (40) in the same container and uid/gid succeeds.
    fake.process(51, 40, "/usr/bin/bash", 1000);
    fake.process(52, 51, shim_str, 1000);
    let admitted = fake.admit_ancestor(52).unwrap();
    assert_eq!(admitted.provider, ProviderKind::Claude);
    assert_eq!(admitted.shim.0, 52);
    assert_eq!(admitted.parent.0, 40);

    // shim (62) -> bash (61) -> init (1) without a provider ancestor is refused.
    fake.process(61, 1, "/usr/bin/bash", 1000);
    fake.process(62, 61, shim_str, 1000);
    assert_eq!(fake.admit_ancestor(62), Err(Refusal::UnknownProcess));

    // An intermediate ancestor running under another uid is refused.
    fake.process(71, 40, "/usr/bin/bash", 1001);
    fake.process(72, 71, shim_str, 1000);
    assert_eq!(fake.admit_ancestor(72), Err(Refusal::UnknownProcess));

    // Exceeding the 16-hop ancestor bound is refused.
    let mut parent = 40;
    for hop in 0..17 {
        let pid = 200 + hop;
        fake.process(pid, parent, "/usr/bin/bash", 1000);
        parent = pid;
    }
    fake.process(250, parent, shim_str, 1000);
    assert_eq!(fake.admit_ancestor(250), Err(Refusal::UnknownProcess));
}
