use super::{Error, Result};
use std::{
    cell::RefCell,
    future::Future,
    time::{Duration, Instant},
};

tokio::task_local! {
    static INVOCATION: RefCell<Measurements>;
}

#[derive(Default)]
pub(super) struct Measurements {
    pub(super) copy_bytes: u64,
    pub(super) copy_rows: u64,
    pub(super) staged_read_bytes: u64,
    pub(super) projection_read_bytes: u64,
    pub(super) projection_rows: u64,
    pub(super) payload_bytes: u64,
    pub(super) largest_db_part: u64,
    pub(super) object_read_bytes: u64,
    pub(super) object_write_bytes: u64,
    pub(super) largest_object_part: u64,
    pub(super) s3_retries: u64,
    pub(super) initial_object_copy: Duration,
    pub(super) initial_object_verify: Duration,
    pub(super) initial_copy: Duration,
    pub(super) stage_recheck: Duration,
    pub(super) database: Duration,
    pub(super) final_objects: Duration,
    pub(super) final_object_bytes: u64,
    pub(super) projection_reused: bool,
    elapsed: Duration,
    rss: u64,
}

pub(super) async fn record<T>(work: impl Future<Output = Result<T>>) -> Result<(T, Measurements)> {
    INVOCATION
        .scope(RefCell::new(Measurements::default()), async {
            let started = Instant::now();
            let result = work.await?;
            let mut stats = INVOCATION.with(|state| state.take());
            stats.elapsed = started.elapsed();
            stats.rss = rss_bytes()?;
            Ok((result, stats))
        })
        .await
}

pub(super) fn active() -> bool {
    INVOCATION.try_with(|_| ()).is_ok()
}

pub(super) fn observe(measure: impl FnOnce(&mut Measurements)) {
    let _ = INVOCATION.try_with(|state| measure(&mut state.borrow_mut()));
}

impl Measurements {
    pub(super) fn database_part(&mut self, bytes: usize) {
        self.largest_db_part = self.largest_db_part.max(bytes as u64);
    }

    pub(super) fn object_read(&mut self, bytes: u64) {
        self.object_read_bytes += bytes;
    }

    pub(super) fn object_written(&mut self, bytes: u64, part: u64) {
        self.object_write_bytes += bytes;
        self.largest_object_part = self.largest_object_part.max(part);
    }

    pub(super) fn object_bytes(&self) -> u64 {
        self.object_read_bytes + self.object_write_bytes
    }

    pub(super) fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "bytes": (self.copy_bytes + self.staged_read_bytes + self.projection_read_bytes
                       + self.payload_bytes + self.object_bytes()).to_string(),
            "rows": (self.copy_rows + self.projection_rows).to_string(),
            "copy_rows": self.copy_rows.to_string(),
            "copy_bytes": self.copy_bytes.to_string(),
            "stage_read_bytes": self.staged_read_bytes.to_string(),
            "projection_rows": self.projection_rows.to_string(),
            "projection_read_bytes": self.projection_read_bytes.to_string(),
            "payload_bytes": self.payload_bytes.to_string(),
            "largest_db_part": self.largest_db_part.to_string(),
            "object_read_bytes": self.object_read_bytes.to_string(),
            "object_write_bytes": self.object_write_bytes.to_string(),
            "largest_object_part": self.largest_object_part.to_string(),
            "s3_retries": self.s3_retries.to_string(),
            "rss_bytes": self.rss.to_string(),
            "elapsed_ns": self.elapsed.as_nanos().to_string(),
            "initial_object_copy_ns": self.initial_object_copy.as_nanos().to_string(),
            "initial_object_verify_ns": self.initial_object_verify.as_nanos().to_string(),
            "initial_copy_ns": self.initial_copy.as_nanos().to_string(),
            "stage_recheck_ns": self.stage_recheck.as_nanos().to_string(),
            "database_ns": self.database.as_nanos().to_string(),
            "final_object_transfer_ns": self.final_objects.as_nanos().to_string(),
            "final_object_bytes": self.final_object_bytes.to_string(),
            "projection_reused": self.projection_reused,
        })
    }
}

fn rss_bytes() -> Result<u64> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()?;
    if !output.status.success() {
        return Err(Error::Unproved("import process RSS"));
    }
    std::str::from_utf8(&output.stdout)
        .map_err(|_| Error::Unproved("import process RSS"))?
        .trim()
        .parse::<u64>()
        .ok()
        .and_then(|kib| kib.checked_mul(1024))
        .filter(|bytes| *bytes > 0)
        .ok_or(Error::Unproved("import process RSS"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure_first_transfer(stats: &mut Measurements) {
        stats.copy_rows += 3;
        stats.copy_bytes += 20;
        stats.database_part(12);
        stats.database_part(8);
        stats.object_written(24, 8);
        stats.object_read(24);
    }

    fn measure_reused_projection(stats: &mut Measurements) {
        stats.object_read(24);
        stats.projection_reused = true;
    }

    #[tokio::test]
    async fn measurements_report_parts_and_do_not_carry_work_between_invocations() {
        let (_, first) = record(async {
            observe(measure_first_transfer);
            Ok(())
        })
        .await
        .unwrap();
        let (_, reused) = record(async {
            observe(measure_reused_projection);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            (first.copy_bytes, first.copy_rows, first.largest_db_part),
            (20, 3, 12)
        );
        assert_eq!((first.object_bytes(), first.largest_object_part), (48, 8));
        assert_eq!(
            (reused.copy_bytes, reused.copy_rows, reused.largest_db_part),
            (0, 0, 0)
        );
        assert_eq!((reused.object_bytes(), reused.largest_object_part), (24, 0));
        assert!(reused.projection_reused);
    }
}
