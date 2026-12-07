use super::{Error, Result};
pub(super) use checklist_move_json::measurement::Measurements;
use std::{cell::RefCell, future::Future, time::Instant};

tokio::task_local! {
    static INVOCATION: RefCell<Measurements>;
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

pub(super) fn observe(measure: impl FnOnce(&mut Measurements)) {
    let _ = INVOCATION.try_with(|state| measure(&mut state.borrow_mut()));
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
        assert_eq!(first.json()["bytes"], "68");
        assert_eq!(first.largest_object_part, 8);
        assert_eq!(
            (reused.copy_bytes, reused.copy_rows, reused.largest_db_part),
            (0, 0, 0)
        );
        assert_eq!(reused.json()["bytes"], "24");
        assert_eq!(reused.largest_object_part, 0);
        assert!(reused.projection_reused);
    }
}
