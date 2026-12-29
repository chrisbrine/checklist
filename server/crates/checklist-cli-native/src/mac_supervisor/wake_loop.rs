//! Infinite exponential-backoff reconnect loop for the Mac wake delivery stream.
use std::time::Duration;
use tokio::{sync::watch, time::Instant};

pub(crate) const DEFAULT_BACKOFF: BackoffConfig = BackoffConfig {
    initial: Duration::from_secs(1),
    max: Duration::from_secs(60),
    steady: Duration::from_secs(20),
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct BackoffConfig {
    pub(crate) initial: Duration,
    pub(crate) max: Duration,
    pub(crate) steady: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StepOutcome {
    Ended,
    StaleCheckpoint,
    Error(String),
}

pub(crate) async fn run_reconnect_loop<F>(
    cfg: BackoffConfig,
    mut stop: watch::Receiver<bool>,
    mut attempt: F,
) where
    F: AsyncFnMut(&mut Option<String>) -> StepOutcome,
{
    let (mut cp, mut wait) = (None, cfg.initial);
    while !*stop.borrow_and_update() {
        let t0 = Instant::now();
        let res = tokio::select! { biased; _ = stopped(&mut stop) => return, _r = attempt(&mut cp) => _r };
        match res {
            StepOutcome::Ended => {}
            StepOutcome::StaleCheckpoint => cp = None,
            StepOutcome::Error(e) => eprintln!("Checklist Mac wake error; reconnecting: {e}"),
        }
        if t0.elapsed() >= cfg.steady {
            wait = cfg.initial;
        }
        let delay = wait;
        wait = wait.saturating_mul(2).min(cfg.max);
        tokio::select! { biased; _ = stopped(&mut stop) => return, _ = tokio::time::sleep(delay) => {} }
    }
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    while !*stop.borrow_and_update() && stop.changed().await.is_ok() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn default_backoff_bounds_are_ordered() {
        assert_eq!(DEFAULT_BACKOFF.initial, Duration::from_secs(1));
        assert_eq!(DEFAULT_BACKOFF.max, Duration::from_secs(60));
        assert_eq!(DEFAULT_BACKOFF.steady, Duration::from_secs(20));
    }

    fn step_outcome(step: usize, cp: &mut Option<String>, tx: &watch::Sender<bool>) -> StepOutcome {
        match step {
            1 => {
                *cp = Some("cp-1".to_owned());
                StepOutcome::Error("wake_machine failed".to_owned())
            }
            2 => StepOutcome::Error("protocol error".to_owned()),
            3 | 4 => StepOutcome::Ended,
            5 => StepOutcome::StaleCheckpoint,
            _ => {
                let _ = tx.send(true);
                StepOutcome::Ended
            }
        }
    }

    fn record_backoff_step(
        seen: &Mutex<Vec<(Option<String>, Instant)>>,
        step: &mut usize,
        cp: &mut Option<String>,
        tx: &watch::Sender<bool>,
    ) -> StepOutcome {
        seen.lock().unwrap().push((cp.clone(), Instant::now()));
        *step += 1;
        step_outcome(*step, cp, tx)
    }

    #[tokio::test]
    async fn survives_errors_and_rapid_disconnects_with_exponential_backoff_and_cancels() {
        let (tx, rx) = watch::channel(false);
        let cfg = BackoffConfig {
            initial: Duration::from_millis(15),
            max: Duration::from_millis(45),
            steady: Duration::from_secs(10),
        };
        let seen = Arc::new(Mutex::new(Vec::<(Option<String>, Instant)>::new()));
        let (seen_c, tx_c, mut step) = (Arc::clone(&seen), tx.clone(), 0usize);
        let probe =
            async move |cp: &mut Option<String>| record_backoff_step(&seen_c, &mut step, cp, &tx_c);
        run_reconnect_loop(cfg, rx, probe).await;
        let log = seen.lock().unwrap();
        assert_eq!(log.len(), 6, "all 6 reconnect attempts ran without dying");
        assert_eq!(log[0].0, None);
        assert_eq!(log[1].0.as_deref(), Some("cp-1"));
        assert_eq!(log[4].0.as_deref(), Some("cp-1"));
        assert_eq!(log[5].0, None, "409 StaleCheckpoint cleared cursor");
        let gaps: Vec<Duration> = log.windows(2).map(|w| w[1].1 - w[0].1).collect();
        assert!(gaps[0] >= Duration::from_millis(10));
        assert!(gaps[1] >= Duration::from_millis(20));
        assert!(gaps[2] >= Duration::from_millis(35));
        assert!(gaps[3] >= Duration::from_millis(35));
    }

    fn stop_after(tx: &watch::Sender<bool>, delay: Duration) {
        let tx = tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.send(true);
        });
    }

    async fn steady_step(
        times: &Mutex<Vec<Instant>>,
        step: &mut usize,
        tx: &watch::Sender<bool>,
    ) -> StepOutcome {
        times.lock().unwrap().push(Instant::now());
        *step += 1;
        match *step {
            1 => StepOutcome::Error("transient".to_owned()),
            2 => {
                tokio::time::sleep(Duration::from_millis(50)).await;
                StepOutcome::Ended
            }
            _ => {
                stop_after(tx, Duration::from_millis(5));
                StepOutcome::Error("stop during sleep".to_owned())
            }
        }
    }

    async fn run_steady(
        cfg: BackoffConfig,
        rx: watch::Receiver<bool>,
        times: Arc<Mutex<Vec<Instant>>>,
        tx: watch::Sender<bool>,
    ) {
        let mut step = 0usize;
        let probe = async move |_: &mut Option<String>| steady_step(&times, &mut step, &tx).await;
        run_reconnect_loop(cfg, rx, probe).await;
    }

    #[tokio::test]
    async fn steady_connection_resets_backoff_and_shutdown_interrupts_sleep() {
        let (tx, rx) = watch::channel(false);
        let cfg = BackoffConfig {
            initial: Duration::from_millis(15),
            max: Duration::from_secs(5),
            steady: Duration::from_millis(40),
        };
        let times = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let handle = tokio::spawn(run_steady(cfg, rx, Arc::clone(&times), tx));
        tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("shutdown cancels backoff sleep promptly")
            .unwrap();
        let log = times.lock().unwrap();
        assert_eq!(log.len(), 3);
        assert!(log[2] - log[1] < Duration::from_millis(200));
    }
}
