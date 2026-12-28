use super::{Fixture, catalog};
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
use checklist_domain::source_capture::{MAX_EXCLUDED_SAMPLE_PATHS, extract_limit_details};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Seek},
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    time::{Duration, SystemTime},
};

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
    symlink("../manual/claude-rules.md", fixture.repo.join("sub/CLAUDE.md")).unwrap();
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
    let huge = OpenOptions::new().write(true).open(fixture.repo.join("unrelated/dir_0/f_0000.txt")).unwrap();
    huge.set_len(MAX_BYTES + 4096).unwrap();
    let mut claim_bytes = 0usize;
    for i in 0..40 {
        let body = vec![b'm'; 2400];
        claim_bytes += body.len();
        fixture.put(&format!("claim/tracked_{i:02}.cs"), &body);
    }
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
    assert_eq!((&files["claim/tracked_00.cs"]["executable"], &files["claim/tracked_40.cs"]["kind"], &files["claim/new_24.cs"]["kind"]), (&serde_json::json!(true), &serde_json::json!("deleted"), &serde_json::json!("file")));
    assert_eq!(files["claim/ignored-explicit.txt"]["sha256"], sha(b"explicit ignored\n"));
    assert!(files.get("claim/ignored-skip.txt").is_none() && files.get("unrelated/dir_0/f_0000.txt").is_none() && files.get("other_work/u_000.txt").is_none());
    let inst: Vec<&str> = captured.instruction_refs.iter().map(|i| i["path"].as_str().unwrap()).collect();
    assert_eq!(inst, vec!["AGENTS.md", "docs/agents/rules.md", "sub/CLAUDE.md"]);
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
    let obs = Observation::from(&fs::metadata(fixture.repo.join("sample.txt")).unwrap());
    let now = SystemTime::now();
    assert!(obs.is_racy(now, now));
    let later = now + Duration::from_secs(3);
    assert!(!obs.is_racy(later, later + Duration::from_millis(10)));
    assert!(obs.is_racy(later, now));
}

#[test]
fn scoped_capture_preserves_literal_pathspecs_deleted_instructions_and_path_safety() {
    let fixture = Fixture::new();
    fixture.git(&["init", "-q"]);
    fixture.put("AGENTS.md", b"old rules\n");
    fixture.put("claim/weird-[a]*?.txt", b"literal\n");
    fixture.put("claim/other.txt", b"other\n");
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "base"]);
    fixture.git(&["rm", "-q", "AGENTS.md"]);
    let workspace = pinned(&fixture.repo);

    let includes = ["claim/weird-[a]*?.txt".to_owned()];
    let (archive, captured) = run_stage_into(&workspace, CaptureSelection { include_paths: &includes, additional_paths: &[] }).unwrap();
    let (_, index) = catalog(&archive);
    assert!(index["files"].get("claim/weird-[a]*?.txt").is_some() && index["files"].get("claim/other.txt").is_none());
    assert_eq!(index["files"]["AGENTS.md"]["kind"], "deleted");
    assert!(captured.instruction_refs.is_empty());

    let missing = ["claim/missing.txt".to_owned()];
    assert_eq!(run_stage_into(&workspace, CaptureSelection { include_paths: &missing, additional_paths: &[] }).err().unwrap().to_string(), "SOURCE_SCOPE_PATH_NOT_FOUND");

    fs::write(fixture.base.join("outside.txt"), b"secret").unwrap();
    symlink("../../outside.txt", fixture.repo.join("claim/escape")).unwrap();
    let esc = ["claim/escape".to_owned()];
    assert_eq!(run_stage_into(&workspace, CaptureSelection { include_paths: &esc, additional_paths: &[] }).err().unwrap().to_string(), "SOURCE_PATH_OUTSIDE_SCOPE");
}
