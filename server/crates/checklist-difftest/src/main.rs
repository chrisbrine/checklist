use checklist_difftest::invocation::Comparison;
use std::{
    env,
    process::{Command, ExitCode},
};

fn main() -> ExitCode {
    let mut args: Vec<_> = env::args().skip(1).collect();
    if let Err(error) = Comparison::parse(args.clone()) {
        eprintln!("{error}");
        eprintln!(
            "Usage: checklist-difftest compare --suite PACKAGE [--case CASE] --rust-url http://127.0.0.1:PORT --evidence FILE|-"
        );
        return ExitCode::FAILURE;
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

    // The integration runner owns the HTTP, signing and PostgreSQL dependencies.
    // Invoke the same executable Cargo uses for the component gate.
    let mut invocation = Command::new(env!("CARGO"));
    invocation.args([
        "test",
        "--locked",
        "-p",
        "checklist-difftest",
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
