use std::{fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt, path::Path};

// Public test vector for the scalar consisting of the bytes 0 through 31.
pub(super) fn write(path: &Path) {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(
            concat!(
                "AGE-SECRET-KEY-1QQQSYQCYQ5RQWZQFPG9SCRGWPUGPZYSNZS23V9CCRYDPK8QARC0SWRYDWG",
                "\n"
            )
            .as_bytes(),
        )
        .unwrap();
}
