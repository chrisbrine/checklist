use std::{
    env,
    io::{self, Write},
    path::PathBuf,
};

pub(crate) const S3_VARS: &[&str] = &[
    "CHECKLIST_TEST_DATABASE_URL",
    "CHECKLIST_TEST_S3_ADDR",
    "CHECKLIST_TEST_S3_SCRATCH_DIR",
];

pub(crate) fn require_env(case: &str, vars: &[&str], tools: &[&str]) -> bool {
    let strict = env::var_os("CHECKLIST_GATE_RUN_DIR").is_some();
    if let Some(var) = vars
        .iter()
        .copied()
        .find(|var| env::var_os(var).is_none_or(|v| v.is_empty()))
    {
        return skip_or_fail(case, &format!("{var} unset"), strict);
    }
    require_pg_tools(case, tools, strict)
}

fn require_pg_tools(case: &str, tools: &[&str], strict: bool) -> bool {
    if tools.is_empty() {
        return true;
    }
    let Some(dir) = env::var_os("CHECKLIST_4B_PG_TOOLS").filter(|v| !v.is_empty()) else {
        return skip_or_fail(case, "CHECKLIST_4B_PG_TOOLS unset", strict);
    };
    let dir = PathBuf::from(dir);
    for tool in tools {
        assert!(
            dir.join(tool).is_file(),
            "incremental_backups::{case}: {tool} missing under CHECKLIST_4B_PG_TOOLS ({})",
            dir.display()
        );
    }
    true
}

fn skip_or_fail(case: &str, reason: &str, strict: bool) -> bool {
    assert!(
        !strict,
        "incremental_backups::{case} missing gate prerequisite: {reason}"
    );
    let _ = writeln!(
        io::stderr(),
        "incremental_backups::{case} skipped: {reason}"
    );
    false
}
