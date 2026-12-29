use super::{Fixture, catalog};
#[cfg(windows)]
use super::create_dir_link;
use crate::source_capture::{
    git::Git,
    paths::{Observation, open_git_root as open_root},
    snapshot::{
        ArchiveWriter, CaptureSelection, CapturedSource, MAX_BYTES,
        scan::{CapturePlan, build_plan, write_plan},
        sha, stage_into,
        verify::verify_unchanged,
    },
    workspace::{BoundWorkspace, identity, unnamed_stage},
};
#[cfg(unix)]
use crate::source_capture::provenance::mark_broker_attachment;
#[cfg(unix)]
use checklist_client::commands::mcp::channel::WORKSPACE_ATTACHMENT_PREFIX;
use checklist_domain::source_capture::{MAX_EXCLUDED_SAMPLE_PATHS, extract_limit_details};
#[cfg(unix)]
use std::{
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek},
    path::Path,
    time::{Duration, SystemTime},
};
#[cfg(unix)]
use uuid::Uuid;

pub(super) fn pinned(repo: &Path) -> BoundWorkspace {
    let pin = identity(&open_root(repo).unwrap()).unwrap();
    BoundWorkspace::from_pinned_root(repo, pin).unwrap()
}

pub(super) fn run_stage_into(
    workspace: &BoundWorkspace,
    selection: CaptureSelection<'_>,
) -> io::Result<(Vec<u8>, CapturedSource)> {
    let mut output = unnamed_stage()?;
    let res = stage_into(workspace, selection, &mut output, || Ok(()));
    if res.is_err() {
        assert_eq!(output.metadata().unwrap().len(), 0, "zero partial writes");
    }
    let captured = res?;
    output.rewind()?;
    let mut bytes = Vec::new();
    output.read_to_end(&mut bytes)?;
    Ok((bytes, captured))
}

fn seed_large_shared_repo(fixture: &Fixture) {
    fixture.git(&["init", "-q"]);
    fixture.put(".gitignore", b"claim/ignored-*.txt\n");
    fixture.put("AGENTS.md", b"Follow docs/agents/rules.md.\n");
    fixture.put("docs/agents/rules.md", b"Keep proofs exact.\n");
    fixture.put("manual/claude-rules.md", b"Symlinked instruction body.\n");
    fs::create_dir_all(fixture.repo.join("sub")).unwrap();
    #[cfg(unix)]
    symlink("../manual/claude-rules.md", fixture.repo.join("sub/CLAUDE.md")).unwrap();
    #[cfg(windows)]
    fixture.put("sub/CLAUDE.md", b"Instruction body.\n");
    for i in 0..43 {
        fixture.put(&format!("claim/tracked_{i:02}.cs"), b"initial\n");
    }
    for i in 0..600 {
        fixture.put(&format!("unrelated/dir_{}/f_{i:04}.txt", i % 10), b"base\n");
    }
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "base"]);
}

fn mutate_large_shared_repo(fixture: &Fixture) {
    let huge_path = fixture.repo.join("unrelated/dir_0/f_0000.txt");
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("fsutil")
            .args(["sparse", "setflag"])
            .arg(&huge_path)
            .status();
    }
    let huge = OpenOptions::new().write(true).open(&huge_path).unwrap();
    huge.set_len(MAX_BYTES + 4096).unwrap();
    let mut claim_bytes = 0usize;
    for i in 0..40 {
        let body = vec![b'm'; 2400];
        claim_bytes += body.len();
        fixture.put(&format!("claim/tracked_{i:02}.cs"), &body);
    }
    #[cfg(unix)]
    fs::set_permissions(fixture.repo.join("claim/tracked_00.cs"), fs::Permissions::from_mode(0o755)).unwrap();
    for i in 40..43 {
        fs::rename(fixture.repo.join(format!("claim/tracked_{i:02}.cs")), fixture.base.join(format!("deleted_{i:02}.cs"))).unwrap();
    }
    for i in 0..25 {
        let len = if i == 24 { 166_516 - claim_bytes } else { 2800 };
        claim_bytes += len;
        fixture.put(&format!("claim/new_{i:02}.cs"), &vec![b'n'; len]);
    }
    assert_eq!(claim_bytes, 166_516);
    fixture.put("claim/ignored-explicit.txt", b"explicit ignored\n");
    fixture.put("claim/ignored-skip.txt", b"must stay excluded\n");
    for i in 1..10 {
        fixture.put(&format!("unrelated/dir_{}/f_{i:04}.txt", i % 10), b"dirty\n");
    }
    for i in 0..200 {
        fixture.put(&format!("other_work/u_{i:03}.txt"), b"unrelated untracked\n");
    }
}

fn assert_scoped_capture_proof(fixture: &Fixture, archive: &[u8], captured: &CapturedSource) {
    let (manifest_bytes, index) = catalog(archive);
    assert_eq!((captured.bytes as usize, &captured.sha256, &captured.archive_sha256), (archive.len(), &sha(manifest_bytes), &sha(archive)));
    assert!(captured.base_revision.is_some());
    assert_eq!(captured.index_sha256, sha(&fs::read(fixture.repo.join(".git/index")).unwrap()));
    let files = &index["files"];
    assert_eq!(
        (&files["claim/tracked_00.cs"]["executable"], &files["claim/tracked_40.cs"]["kind"], &files["claim/new_24.cs"]["kind"]),
        (&serde_json::json!(cfg!(unix)), &serde_json::json!("deleted"), &serde_json::json!("file"))
    );
    assert_eq!(files["claim/ignored-explicit.txt"]["sha256"], sha(b"explicit ignored\n"));
    assert!(files.get("claim/ignored-skip.txt").is_none() && files.get("unrelated/dir_0/f_0000.txt").is_none() && files.get("other_work/u_000.txt").is_none());
    let inst: Vec<&str> = captured.instruction_refs.iter().map(|i| i["path"].as_str().unwrap()).collect();
    assert_eq!(inst, vec!["AGENTS.md", "docs/agents/rules.md", "sub/CLAUDE.md"]);
    #[cfg(unix)]
    assert_eq!(captured.instruction_refs[2]["resolved_path"], "manual/claude-rules.md");
    let rel = captured.relevance.as_ref().expect("scoped relevance");
    assert!(rel.validate() && rel.mode == "scoped" && rel.include_paths == vec!["claim"]);
    assert_eq!((rel.excluded_unrelated_edits.tracked_changed_count, rel.excluded_unrelated_edits.untracked_count, rel.excluded_unrelated_edits.total_count, rel.excluded_unrelated_edits.sample_paths.len(), rel.excluded_unrelated_edits.sample_truncated), (10, 200, 210, MAX_EXCLUDED_SAMPLE_PATHS, true));
    assert_eq!(index["scope"], serde_json::to_value(rel).unwrap());
}

#[test]
fn scoped_capture_handles_large_tracked_tree_small_claim_and_discloses_excluded_edits() {
    let fixture = Fixture::new();
    seed_large_shared_repo(&fixture);
    mutate_large_shared_repo(&fixture);
    let workspace = pinned(&fixture.repo);

    let whole_err = run_stage_into(&workspace, CaptureSelection::default()).err().expect("oversize");
    assert_eq!(whole_err.to_string(), "SOURCE_LIMIT_EXCEEDED");
    let d = extract_limit_details(&whole_err).expect("structured details");
    assert_eq!((d.dimension.as_str(), d.unit.as_str(), d.limit), ("archive_bytes", "bytes", MAX_BYTES));
    assert!(d.measured > MAX_BYTES && d.next_action.contains("include_paths"));

    let includes = ["claim".to_owned()];
    let additional = ["claim/ignored-explicit.txt".to_owned()];
    let (archive, captured) = run_stage_into(&workspace, CaptureSelection { include_paths: &includes, additional_paths: &additional }).unwrap();
    assert_scoped_capture_proof(&fixture, &archive, &captured);
}

fn stage_plan_snapshot(root: &fs::File, git: &Git, selection: CaptureSelection<'_>) -> (SystemTime, CapturePlan, super::Catalog) {
    let pass_start = SystemTime::now();
    let plan = build_plan(root, git, selection).unwrap();
    let mut writer = ArchiveWriter { destination: io::sink(), hash: None, bytes: 0, limit: MAX_BYTES };
    let (cat, _) = write_plan(root, &plan, &mut writer).unwrap();
    (pass_start, plan, cat)
}

#[test]
fn scoped_capture_tolerates_concurrent_unrelated_edits_and_rejects_captured_edits() {
    let fixture = Fixture::new();
    fixture.git(&["init", "-q"]);
    fixture.put("AGENTS.md", b"rules\n");
    fixture.put("claim/a.txt", b"before");
    fixture.put("unrelated/other.txt", b"other0");
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "base"]);

    let root = open_root(&fixture.repo).unwrap();
    let git = Git::select().unwrap();
    let includes = ["claim".to_owned()];
    let sel = CaptureSelection { include_paths: &includes, additional_paths: &[] };

    let (t0, plan, cat) = stage_plan_snapshot(&root, &git, sel);
    fixture.put("unrelated/other.txt", b"edited");
    fixture.put("unrelated/new_unrelated.txt", b"parallel worker output");
    verify_unchanged(&root, &git, &plan, &cat, t0).unwrap();

    // Equal-length concurrent edit to captured file fails.
    fixture.put("claim/a.txt", b"after!");
    assert_eq!(verify_unchanged(&root, &git, &plan, &cat, t0).unwrap_err().to_string(), "SOURCE_CHANGED");

    // Concurrent new untracked file inside scope fails.
    let (t1, plan, cat) = stage_plan_snapshot(&root, &git, sel);
    fixture.put("claim/sneaky.txt", b"added mid capture");
    assert_eq!(verify_unchanged(&root, &git, &plan, &cat, t1).unwrap_err().to_string(), "SOURCE_CHANGED");

    // Concurrent edit to project instruction file fails.
    let (t2, plan, cat) = stage_plan_snapshot(&root, &git, sel);
    fixture.put("AGENTS.md", b"edits\n");
    assert_eq!(verify_unchanged(&root, &git, &plan, &cat, t2).unwrap_err().to_string(), "SOURCE_CHANGED");
}

#[test]
fn observation_racy_window_distinguishes_fresh_old_and_clock_skewed_files() {
    let fixture = Fixture::new();
    fixture.put("sample.txt", b"bytes");
    let obs = Observation::from_file(&File::open(fixture.repo.join("sample.txt")).unwrap()).unwrap();
    let now = SystemTime::now();
    assert!(obs.is_racy(now, now));
    let later = now + Duration::from_secs(3);
    assert!(!obs.is_racy(later, later + Duration::from_millis(10)));
    assert!(obs.is_racy(later, now));
}

#[test]
fn scoped_capture_preserves_literal_pathspecs_deleted_instructions_and_path_safety() {
    let weird = if cfg!(windows) { "claim/weird-[a].txt" } else { "claim/weird-[a]*?.txt" };
    let fixture = Fixture::new();
    fixture.git(&["init", "-q"]);
    fixture.put("AGENTS.md", b"old rules\n");
    fixture.put(weird, b"literal\n");
    fixture.put("claim/other.txt", b"other\n");
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "base"]);
    fixture.git(&["rm", "-q", "AGENTS.md"]);
    let workspace = pinned(&fixture.repo);

    let includes = [weird.to_owned()];
    let (archive, captured) = run_stage_into(&workspace, CaptureSelection { include_paths: &includes, additional_paths: &[] }).unwrap();
    let (_, index) = catalog(&archive);
    assert!(index["files"].get(weird).is_some() && index["files"].get("claim/other.txt").is_none());
    assert_eq!(index["files"]["AGENTS.md"]["kind"], "deleted");
    assert!(captured.instruction_refs.is_empty());

    let missing = ["claim/missing.txt".to_owned()];
    assert_eq!(run_stage_into(&workspace, CaptureSelection { include_paths: &missing, additional_paths: &[] }).err().unwrap().to_string(), "SOURCE_SCOPE_PATH_NOT_FOUND");

    #[cfg(unix)]
    {
        fs::write(fixture.base.join("outside.txt"), b"secret").unwrap();
        symlink("../../outside.txt", fixture.repo.join("claim/escape")).unwrap();
        let esc = ["claim/escape".to_owned()];
        assert_eq!(run_stage_into(&workspace, CaptureSelection { include_paths: &esc, additional_paths: &[] }).err().unwrap().to_string(), "SOURCE_PATH_OUTSIDE_SCOPE");
    }
    #[cfg(windows)]
    {
        let out_dir = fixture.base.join("outside_dir");
        fs::create_dir(&out_dir).unwrap();
        fs::write(out_dir.join("secret.txt"), b"secret").unwrap();
        let junc = fixture.repo.join("claim").join("escape");
        create_dir_link(&out_dir, &junc);
        let esc = ["claim/escape/secret.txt".to_owned()];
        assert_eq!(
            run_stage_into(&workspace, CaptureSelection { include_paths: &esc, additional_paths: &[] })
                .err()
                .unwrap()
                .to_string(),
            "SOURCE_GIT_FAILED"
        );
        let root = open_root(&fixture.repo).unwrap();
        assert_eq!(
            crate::source_capture::paths::Leaf::at(&root, "claim/escape/secret.txt")
                .unwrap()
                .stat()
                .unwrap_err()
                .to_string(),
            "SOURCE_PATH_OUTSIDE_SCOPE"
        );
        let _ = fs::remove_dir(&junc);
    }
}

#[cfg(unix)]
fn create_broker_file(repo: &Path, bytes: &[u8]) -> String {
    let id = Uuid::new_v4();
    let name = format!("{WORKSPACE_ATTACHMENT_PREFIX}{}", id.hyphenated());
    let mut file = OpenOptions::new().create_new(true).write(true).open(repo.join(&name)).unwrap();
    file.write_all(bytes).unwrap();
    file.sync_data().unwrap();
    mark_broker_attachment(&file, id).unwrap();
    name
}

#[cfg(unix)]
fn assert_scoped_outside(workspace: &BoundWorkspace, include: &str) {
    let inc = [include.to_owned()];
    let err = run_stage_into(workspace, CaptureSelection { include_paths: &inc, additional_paths: &[] }).err().expect("outside scope");
    assert_eq!(err.to_string(), "SOURCE_PATH_OUTSIDE_SCOPE", "{include}");
}

#[cfg(unix)]
#[test]
fn scoped_symlink_expansion_enforces_gitignore_broker_provenance_and_submodules() {
    let fixture = Fixture::new();
    fixture.git(&["init", "-q"]);
    fixture.put(".gitignore", b".env\nignored_dir/\nignored_hop\n");
    fixture.put("claim/keep.txt", b"ok\n");
    fixture.put("tracked.txt", b"tracked\n");
    fixture.git(&["add", ".gitignore", "claim/keep.txt", "tracked.txt"]);
    fixture.git(&["commit", "-qm", "base"]);
    let head = std::process::Command::new("/usr/bin/git").args(["rev-parse", "HEAD"]).current_dir(&fixture.repo).output().unwrap();
    let sha_hex = String::from_utf8(head.stdout).unwrap().trim().to_owned();
    let workspace = pinned(&fixture.repo);

    // 1. AGENTS.md -> .env (ignored) refuses unless .env is explicit additional_path.
    fixture.put(".env", b"SECRET=1\n");
    symlink(".env", fixture.repo.join("AGENTS.md")).unwrap();
    assert_scoped_outside(&workspace, "claim/keep.txt");
    let (_, cap) = run_stage_into(&workspace, CaptureSelection { include_paths: &["claim/keep.txt".into()], additional_paths: &[".env".into()] }).unwrap();
    assert_eq!(cap.instruction_refs[0]["resolved_path"], ".env");
    fs::rename(fixture.repo.join("AGENTS.md"), fixture.base.join("old-agents")).unwrap();

    // 2. Ignored target and ignored intermediate symlink hop refuse.
    fixture.put("ignored_dir/secret.txt", b"no\n");
    symlink("../ignored_dir/secret.txt", fixture.repo.join("claim/to_ignored")).unwrap();
    assert_scoped_outside(&workspace, "claim/to_ignored");
    symlink("tracked.txt", fixture.repo.join("ignored_hop")).unwrap();
    symlink("../ignored_hop", fixture.repo.join("claim/via_ignored_hop")).unwrap();
    assert_scoped_outside(&workspace, "claim/via_ignored_hop");

    // 3. Broker attachment target refuses unless explicitly passed in additional_paths.
    let broker = create_broker_file(&fixture.repo, b"unpublished broker bytes");
    symlink(format!("../{broker}"), fixture.repo.join("claim/to_broker")).unwrap();
    assert_scoped_outside(&workspace, "claim/to_broker");
    let (_, _) = run_stage_into(&workspace, CaptureSelection { include_paths: &["claim/to_broker".into()], additional_paths: &[broker] }).unwrap();

    // 4. 160000 submodule (both uninitialized and initialized with .git) and files inside refuse.
    fs::create_dir_all(fixture.repo.join("submod")).unwrap();
    fixture.put("submod/secret.txt", b"inside submod\n");
    fixture.git(&["update-index", "--add", "--cacheinfo", &format!("160000,{sha_hex},submod")]);
    symlink("../submod", fixture.repo.join("claim/to_submod")).unwrap();
    symlink("../submod/secret.txt", fixture.repo.join("claim/to_submod_file")).unwrap();
    assert_scoped_outside(&workspace, "claim/to_submod");
    assert_scoped_outside(&workspace, "claim/to_submod_file");
    fixture.put("submod_init/.git/HEAD", b"ref: refs/heads/main\n");
    fixture.put("submod_init/secret.txt", b"nested repo\n");
    symlink("../submod_init", fixture.repo.join("claim/to_submod_init")).unwrap();
    assert_scoped_outside(&workspace, "claim/to_submod_init");
}

#[cfg(unix)]
#[test]
fn scoped_directory_symlinks_handle_dot_and_parent_segments_safely() {
    let fixture = Fixture::new();
    fixture.git(&["init", "-q"]);
    fixture.put(".gitignore", b"ignored_dir/\nother/ignored_sub/\n");
    fixture.put("claim/ok.txt", b"ok\n");
    fixture.put("other/sub/keep.txt", b"keep\n");
    fixture.git(&["add", ".gitignore", "claim/ok.txt", "other/sub/keep.txt"]);
    fixture.git(&["commit", "-qm", "base"]);
    fixture.put("ignored_dir/secret.txt", b"secret\n");
    fixture.put("other/ignored_sub/secret.txt", b"secret\n");
    symlink("../other/.", fixture.repo.join("claim/dir_dot")).unwrap();
    symlink("../other/sub/..", fixture.repo.join("claim/dir_dotdot")).unwrap();
    let workspace = pinned(&fixture.repo);

    let (archive, _) = run_stage_into(&workspace, CaptureSelection { include_paths: &["claim".into()], additional_paths: &[] }).unwrap();
    let (_, index) = catalog(&archive);
    assert_eq!(index["files"]["claim/dir_dot"]["target"], "../other/.");
    assert_eq!(index["files"]["claim/dir_dotdot"]["target"], "../other/sub/..");

    symlink("../ignored_dir/.", fixture.repo.join("claim/bad_dot")).unwrap();
    assert_scoped_outside(&workspace, "claim/bad_dot");
    fs::rename(fixture.repo.join("claim/bad_dot"), fixture.base.join("bad_dot")).unwrap();

    symlink("../other/ignored_sub/..", fixture.repo.join("claim/bad_sub")).unwrap();
    assert_scoped_outside(&workspace, "claim/bad_sub");
}

#[test]
fn git_rm_cached_files_remaining_on_disk_capture_cleanly_in_whole_and_scoped_modes() {
    let fixture = Fixture::new();
    fixture.git(&["init", "-q"]);
    fixture.put("AGENTS.md", b"rules v1\n");
    fixture.put("claim/kept.txt", b"working tree bytes\n");
    fixture.put("other/other.txt", b"other\n");
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "base"]);
    fixture.git(&["rm", "--cached", "-q", "claim/kept.txt", "AGENTS.md"]);
    let workspace = pinned(&fixture.repo);

    let (whole_archive, whole_cap) = run_stage_into(&workspace, CaptureSelection::default()).unwrap();
    let (_, whole_idx) = catalog(&whole_archive);
    assert_eq!(whole_idx["files"]["claim/kept.txt"]["sha256"], sha(b"working tree bytes\n"));
    assert_eq!(whole_idx["files"]["AGENTS.md"]["sha256"], sha(b"rules v1\n"));
    assert_eq!(whole_cap.instruction_refs[0]["path"], "AGENTS.md");

    let (scoped_archive, scoped_cap) = run_stage_into(&workspace, CaptureSelection { include_paths: &["claim".into()], additional_paths: &[] }).unwrap();
    let (_, scoped_idx) = catalog(&scoped_archive);
    assert_eq!(scoped_idx["files"]["claim/kept.txt"]["sha256"], sha(b"working tree bytes\n"));
    assert_eq!(scoped_idx["files"]["AGENTS.md"]["sha256"], sha(b"rules v1\n"));
    assert_eq!(scoped_cap.instruction_refs[0]["path"], "AGENTS.md");
}
