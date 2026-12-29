use super::{
    Fixture,
    scoped::{pinned, run_stage_into},
};
use crate::source_capture::{
    git::bounded_read,
    snapshot::{CaptureSelection, MAX_FILES, records_with_dim},
};
use checklist_domain::source_capture::{
    MAX_GIT_INDEX_BYTES, MAX_GIT_STDERR_BYTES, MAX_GIT_STDOUT_BYTES, MAX_INCLUDE_PATHS,
    MAX_INSTRUCTION_REFS_BYTES, MAX_RELEVANCE_BYTES, extract_limit_details,
};
use std::fs::OpenOptions;

#[test]
fn selection_and_git_output_limits_report_exact_dimensions_without_partial_writes() {
    let fixture = Fixture::new();
    fixture.git(&["init", "-q"]);
    fixture.put("tracked.txt", b"ok\n");
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "base"]);
    let workspace = pinned(&fixture.repo);

    let too_many_extra: Vec<String> = (0..=MAX_FILES).map(|i| format!("f{i}.txt")).collect();
    let err = run_stage_into(&workspace, CaptureSelection { include_paths: &[], additional_paths: &too_many_extra }).err().unwrap();
    let d = extract_limit_details(&err).unwrap();
    assert_eq!((d.dimension.as_str(), d.measured, d.limit), ("additional_paths_count", MAX_FILES as u64 + 1, MAX_FILES as u64));

    let too_many_inc: Vec<String> = (0..=MAX_INCLUDE_PATHS).map(|i| format!("i{i}.txt")).collect();
    let err = run_stage_into(&workspace, CaptureSelection { include_paths: &too_many_inc, additional_paths: &[] }).err().unwrap();
    let d = extract_limit_details(&err).unwrap();
    assert_eq!((d.dimension.as_str(), d.measured, d.limit), ("include_paths_count", MAX_INCLUDE_PATHS as u64 + 1, MAX_INCLUDE_PATHS as u64));

    let big = [b'x'; 65];
    let err = bounded_read(&big[..], 64, "git_stdout_bytes", "ls-tree").unwrap_err();
    let d = extract_limit_details(&err).unwrap();
    assert_eq!((d.dimension.as_str(), d.measured, d.limit, d.measured_at_least, d.git_command.as_deref()), ("git_stdout_bytes", 65, 64, true, Some("ls-tree")));
    assert_eq!((MAX_GIT_STDOUT_BYTES, MAX_GIT_STDERR_BYTES), (24 * 1024 * 1024, 64 * 1024));

    let err = bounded_read(&big[..], 64, "git_stderr_bytes", "status").unwrap_err();
    let d = extract_limit_details(&err).unwrap();
    assert_eq!((d.dimension.as_str(), d.measured_at_least, d.git_command.as_deref()), ("git_stderr_bytes", true, Some("status")));

    let over_untracked = "u\0".repeat(MAX_FILES + 1);
    let err = records_with_dim(over_untracked.as_bytes(), "untracked_files_count").err().unwrap();
    let d = extract_limit_details(&err).unwrap();
    assert_eq!((d.dimension.as_str(), d.measured), ("untracked_files_count", MAX_FILES as u64 + 1));
}

#[test]
fn scope_metadata_git_index_and_instruction_refs_limits_have_zero_partial_writes() {
    let fixture = Fixture::new();
    fixture.git(&["init", "-q"]);
    let mut long_includes = Vec::new();
    for i in 0..260 {
        let name = format!("s/{i:03}/{}", "a".repeat(95));
        fixture.put(&name, b"x");
        long_includes.push(name);
    }
    let err = run_stage_into(&pinned(&fixture.repo), CaptureSelection { include_paths: &long_includes, additional_paths: &[] }).err().unwrap();
    let d = extract_limit_details(&err).unwrap();
    assert_eq!((d.dimension.as_str(), d.limit), ("scope_metadata_bytes", MAX_RELEVANCE_BYTES as u64));
    assert!(d.measured > MAX_RELEVANCE_BYTES as u64);

    let inst = Fixture::new();
    inst.git(&["init", "-q"]);
    for i in 0..320 {
        inst.put(&format!("docs/agents/rule_{i:03}_{}.md", "r".repeat(40)), b"ok\n");
    }
    inst.git(&["add", "."]);
    inst.git(&["commit", "-qm", "many instructions"]);
    let err = run_stage_into(&pinned(&inst.repo), CaptureSelection::default()).err().unwrap();
    let d = extract_limit_details(&err).unwrap();
    assert_eq!((d.dimension.as_str(), d.limit), ("instruction_refs_bytes", MAX_INSTRUCTION_REFS_BYTES as u64));
    assert!(d.measured > MAX_INSTRUCTION_REFS_BYTES as u64);

    let idx = Fixture::new();
    idx.git(&["init", "-q"]);
    idx.put("a.txt", b"x");
    idx.git(&["add", "."]);
    OpenOptions::new().write(true).open(idx.repo.join(".git/index")).unwrap().set_len(MAX_GIT_INDEX_BYTES + 1).unwrap();
    let err = run_stage_into(&pinned(&idx.repo), CaptureSelection::default()).err().unwrap();
    let d = extract_limit_details(&err).unwrap();
    assert_eq!((d.dimension.as_str(), d.measured, d.limit), ("git_index_bytes", MAX_GIT_INDEX_BYTES + 1, MAX_GIT_INDEX_BYTES));
}
