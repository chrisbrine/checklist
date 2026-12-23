//! The lines about channels and calls that the host writes to its journal.

/// Write one line. A control character of an error text becomes a space, so that no text can start
/// a line of its own.
pub(crate) fn log(line: std::fmt::Arguments<'_>) {
    let line = line.to_string().replace(char::is_control, " ");
    #[cfg(test)]
    LINES.with_borrow_mut(|lines| lines.push(line.clone()));
    eprintln!("checklist-container-host: {line}");
}

#[cfg(test)]
thread_local! {
    static LINES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The lines that this thread wrote since the last call.
#[cfg(test)]
pub(crate) fn taken() -> Vec<String> {
    LINES.take()
}

#[cfg(test)]
#[test]
fn a_text_with_a_line_break_stays_one_line() {
    log(format_args!("channel ended: {}", "x\n<3>refused\u{1b}[1m"));
    assert_eq!(taken(), ["channel ended: x <3>refused [1m"]);
}
