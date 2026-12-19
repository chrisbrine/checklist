use std::{env, path::PathBuf};

pub(crate) const S3_VARS: &[&str] = &[
    "CHECKLIST_TEST_DATABASE_URL",
    "CHECKLIST_TEST_S3_ADDR",
    "CHECKLIST_TEST_S3_SCRATCH_DIR",
];

pub(crate) fn require_env(case: &str, vars: &[&str], tools: &[&str]) -> bool {
    for var in vars {
        if env::var_os(var).is_none_or(|v| v.is_empty()) {
            eprintln!("incremental_backups::{case} skipped: {var} unset");
            return false;
        }
    }
    require_pg_tools(case, tools)
}

fn require_pg_tools(case: &str, tools: &[&str]) -> bool {
    if tools.is_empty() {
        return true;
    }
    let Some(dir) = env::var_os("CHECKLIST_4B_PG_TOOLS").filter(|v| !v.is_empty()) else {
        eprintln!("incremental_backups::{case} skipped: CHECKLIST_4B_PG_TOOLS unset");
        return false;
    };
    let dir = PathBuf::from(dir);
    for tool in tools {
        if !dir.join(tool).is_file() {
            eprintln!(
                "incremental_backups::{case} skipped: {tool} missing under CHECKLIST_4B_PG_TOOLS ({})",
                dir.display()
            );
            return false;
        }
    }
    true
}
