fn main() -> std::process::ExitCode {
    let mut stdout = std::io::stdout().lock();
    match checklist_quality::run(std::env::args().skip(1), &mut stdout) {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(error) => {
            eprintln!("quality: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
