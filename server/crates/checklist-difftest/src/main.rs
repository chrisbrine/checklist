use checklist_difftest::{
    DEV_FEATURES_ARGS,
    invocation::{Comparison, PAIRED_TARGETS, paired_target, paired_tests},
};
use checklist_quality_compiler::cargo_command;
use std::{env, fs::OpenOptions, io::Write, process::ExitCode};

fn main() -> ExitCode {
    let mut args: Vec<_> = env::args().skip(1).collect();
    let comparison = match Comparison::parse(args.clone()) {
        Ok(comparison) => comparison,
        Err(error) => return fail(error),
    };
    if comparison.suite == "3I" {
        return assembled(comparison).map_or_else(|error| fail(&error), |()| ExitCode::SUCCESS);
    }
    if comparison.suite != "2D" {
        return fail("comparison suites are 2D and 3I");
    }
    let evidence_flag = args
        .iter()
        .position(|arg| arg == "--evidence")
        .expect("validated evidence flag");
    if args[evidence_flag + 1] != "-" {
        let Ok(base) = env::current_dir() else {
            eprintln!("could not resolve the evidence path from the caller's directory");
            return ExitCode::FAILURE;
        };
        let Ok(evidence) = base
            .join(&args[evidence_flag + 1])
            .into_os_string()
            .into_string()
        else {
            eprintln!("the evidence path must be UTF-8");
            return ExitCode::FAILURE;
        };
        args[evidence_flag + 1] = evidence;
    }
    run_2d_harness(&args)
}

fn run_2d_harness(args: &[String]) -> ExitCode {
    // The integration runner owns the HTTP, signing and PostgreSQL dependencies.
    // Invoke the same executable Cargo uses for the component gate.
    let mut invocation = cargo_command(env!("CARGO"));
    invocation
        .args(["test", "--locked", "-p", "checklist-difftest"])
        .args(DEV_FEATURES_ARGS)
        .args([
            "--test",
            "harness",
            "compare_reference",
            "--",
            "--ignored",
            "--exact",
            "--nocapture",
        ]);
    for (index, value) in args.iter().enumerate() {
        invocation.env(format!("CHECKLIST_DIFF_ARG_{index}"), value);
    }
    invocation.env("CHECKLIST_DIFF_ARG_COUNT", args.len().to_string());
    match invocation.status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(_) => {
            eprintln!("could not start the differential integration runner");
            ExitCode::FAILURE
        }
    }
}

fn fail(error: &str) -> ExitCode {
    eprintln!("{error}");
    ExitCode::FAILURE
}

fn assembled(comparison: Comparison) -> Result<(), String> {
    if comparison.rust_listener.port() != 0 {
        return Err(
            "3I owns its disposable listeners and requires --rust-url http://127.0.0.1:0".into(),
        );
    }
    let tests: Vec<_> = paired_tests(comparison.case.as_deref()).collect();
    if tests.is_empty() {
        return Err("no registered Swift equivalent for the requested 3I case".into());
    }
    let candidate =
        env::var("CHECKLIST_3I_CANDIDATE").map_err(|_| "missing CHECKLIST_3I_CANDIDATE")?;
    if candidate.len() != 64
        || !candidate
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("expected a lowercase SHA-256 3I candidate".into());
    }
    if env::var_os("CHECKLIST_3I_REFERENCE_DIR").is_none() {
        return Err("missing CHECKLIST_3I_REFERENCE_DIR".into());
    }
    let mut receipt = format!("3I Swift comparison candidate {candidate}\n");
    for &target in PAIRED_TARGETS {
        let selected: Vec<_> = tests
            .iter()
            .copied()
            .filter(|test| paired_target(test) == Some(target))
            .collect();
        if selected.is_empty() {
            continue;
        }
        receipt.push_str(&run_paired_target(target, &selected)?);
    }
    if comparison.evidence.as_os_str() == "-" {
        print!("{receipt}");
    } else {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&comparison.evidence)
            .and_then(|mut file| file.write_all(receipt.as_bytes()))
            .map_err(|error| format!("write 3I comparison evidence: {error}"))?;
    }
    Ok(())
}

fn run_paired_target(target: &str, selected: &[&str]) -> Result<String, String> {
    let mut invocation = cargo_command(env!("CARGO"));
    invocation
        .args([
            "test",
            "--locked",
            "-p",
            "checklist-difftest",
            "-p",
            "checklist-dev-features",
            "--features",
            "checklist-dev-features/difftest-fixture,checklist-difftest/assembled-3i",
            "--test",
            target,
            "--",
            "--exact",
            "--test-threads=1",
            "--show-output",
        ])
        .args(selected.iter().copied())
        .env("CHECKLIST_3I_REQUIRE_REFERENCE", "1")
        .env("NO_COLOR", "1");
    let output = invocation
        .output()
        .map_err(|error| format!("start 3I {target}: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        eprint!("{stdout}");
        return Err(format!("3I {target} exited {}", output.status));
    }
    let mut receipt = String::new();
    for test in selected {
        let passed = format!("test {test} ... ok");
        if !stdout.lines().any(|line| line == passed) {
            return Err(format!("3I {target} did not pass registered case {test}"));
        }
        receipt.push_str(&format!("passed {target} {test}\n"));
    }
    receipt.push_str(&stdout);
    Ok(receipt)
}
