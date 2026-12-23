//! The lines about channels and calls that the host writes to its journal.

/// Write one line.
pub(crate) fn log(line: std::fmt::Arguments<'_>) {
    #[cfg(test)]
    LINES.with_borrow_mut(|lines| lines.push(line.to_string()));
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
