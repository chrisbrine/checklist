use std::{
    fmt::Display,
    io::Write,
    mem::MaybeUninit,
    os::fd::RawFd,
    time::{SystemTime, UNIX_EPOCH},
};

/// launchd appends the supervisor's standard error to a protected log file.
const LOG_LIMIT: i64 = 1024 * 1024;
const LINE_LIMIT: usize = 400;

/// Write one reason line to the daemon log. A log above its bound restarts
/// empty first. Callers pass fixed reasons and errors, never codes or keys.
pub fn log_event(scope: &str, reason: &dyn Display) {
    bound(libc::STDERR_FILENO, LOG_LIMIT);
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let _ = std::io::stderr()
        .lock()
        .write_all(line(seconds, scope, reason).as_bytes());
}

fn line(seconds: u64, scope: &str, reason: &dyn Display) -> String {
    let text: String = format!("{scope}: {reason}")
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(LINE_LIMIT)
        .collect();
    format!("{seconds} {text}\n")
}

/// Truncate a regular log file above the limit. Other descriptor kinds stay.
fn bound(fd: RawFd, limit: i64) {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat writes the output buffer for the open descriptor, and
    // ftruncate changes only that regular file.
    unsafe {
        if libc::fstat(fd, stat.as_mut_ptr()) != 0 {
            return;
        }
        let stat = stat.assume_init();
        if stat.st_mode & libc::S_IFMT == libc::S_IFREG && stat.st_size > limit {
            libc::ftruncate(fd, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::OpenOptions, os::fd::AsRawFd};

    #[test]
    fn mac_supervisor_log_writes_one_bounded_line() {
        let entry = line(7, "pairing refused", &"a\nb\tc");
        assert_eq!(entry, "7 pairing refused: a b c\n");
        let long = line(7, "x", &"y".repeat(2 * LINE_LIMIT));
        assert_eq!(long.len(), "7 ".len() + LINE_LIMIT + 1);
    }

    #[test]
    fn mac_supervisor_log_truncates_above_its_limit() {
        let path = std::env::temp_dir().join(format!("checklist-log-{}", std::process::id()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(&[b'x'; 64]).unwrap();
        bound(file.as_raw_fd(), 100);
        assert_eq!(file.metadata().unwrap().len(), 64);
        bound(file.as_raw_fd(), 10);
        assert_eq!(file.metadata().unwrap().len(), 0);
        file.write_all(b"next\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"next\n");
        std::fs::remove_file(&path).unwrap();
    }
}
