use std::{fmt, time::Duration};

#[derive(Default)]
pub(super) struct Usage {
    pub rss_kib: u64,
    high_water_kib: Option<u64>,
    pss_kib: Option<u64>,
}

impl fmt::Display for Usage {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(output, "RSS {} KiB", self.rss_kib)?;
        if let Some(value) = self.high_water_kib {
            write!(output, ", HWM {value} KiB")?;
        }
        if let Some(value) = self.pss_kib {
            write!(output, ", PSS {value} KiB")?;
        }
        Ok(())
    }
}

pub(super) async fn sample(pid: u32) -> Usage {
    let mut max = Usage::default();
    for _ in 0..3 {
        let usage = read_usage(pid);
        max.rss_kib = max.rss_kib.max(usage.rss_kib);
        max.high_water_kib = max.high_water_kib.max(usage.high_water_kib);
        max.pss_kib = max.pss_kib.max(usage.pss_kib);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    max
}

#[cfg(target_os = "linux")]
fn read_usage(pid: u32) -> Usage {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let pss_kib = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
        .ok()
        .and_then(|data| kib_field(&data, "Pss:"));
    Usage {
        rss_kib: kib_field(&status, "VmRSS:").expect("VmRSS is present"),
        high_water_kib: kib_field(&status, "VmHWM:"),
        pss_kib,
    }
}

#[cfg(target_os = "linux")]
fn kib_field(data: &str, field: &str) -> Option<u64> {
    data.lines()
        .find_map(|line| line.strip_prefix(field))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(target_os = "macos")]
fn read_usage(pid: u32) -> Usage {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    assert!(output.status.success());
    Usage {
        rss_kib: std::str::from_utf8(&output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
        ..Usage::default()
    }
}
