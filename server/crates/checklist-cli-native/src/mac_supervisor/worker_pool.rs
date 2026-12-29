//! Non-blocking worker reaping and bounded accept/update select loop for the Mac supervisor.
use std::{ops::ControlFlow, time::Duration};
use tokio::{task::JoinSet, time::Instant};

pub(crate) const MAX_WORKERS: usize = 16;

pub(crate) async fn run_supervisor_loop<T, F: Future<Output = ()> + Send + 'static>(
    max: usize,
    every: Duration,
    mut accept: impl AsyncFnMut() -> ControlFlow<(), Option<T>>,
    mut serve: impl FnMut(T) -> F,
    mut on_check: impl FnMut(bool) -> ControlFlow<()>,
) {
    let (mut workers, mut next) = (JoinSet::new(), Instant::now() + every);
    loop {
        while workers.try_join_next().is_some() {}
        let accepted = tokio::select! {
            _ = tokio::time::sleep_until(next) => {
                while workers.try_join_next().is_some() {}
                next = Instant::now() + every;
                if on_check(workers.is_empty()).is_break() { return; }
                continue;
            }
            _done = workers.join_next(), if !workers.is_empty() => continue,
            _accepted = accept(), if workers.len() < max => _accepted,
        };
        match accepted {
            ControlFlow::Break(()) => return,
            ControlFlow::Continue(Some(item)) => {
                workers.spawn(serve(item));
            }
            ControlFlow::Continue(None) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::sync::{Notify, mpsc};

    async fn wait_for(label: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !ready() {
            assert!(Instant::now() < deadline, "{label}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn run_worker(gate: Arc<Notify>, started: Arc<AtomicUsize>) {
        started.fetch_add(1, Ordering::SeqCst);
        gate.notified().await;
    }

    async fn recv_gate(
        rx: &mut mpsc::Receiver<Arc<Notify>>,
    ) -> ControlFlow<(), Option<Arc<Notify>>> {
        match rx.recv().await {
            Some(gate) => ControlFlow::Continue(Some(gate)),
            None => ControlFlow::Break(()),
        }
    }

    fn record_check(is_idle: bool, busy: &AtomicUsize, idle: &AtomicUsize) -> ControlFlow<()> {
        let counter = if is_idle { idle } else { busy };
        counter.fetch_add(1, Ordering::SeqCst);
        ControlFlow::Continue(())
    }

    fn spawn_test_loop(
        mut rx: mpsc::Receiver<Arc<Notify>>,
        started: Arc<AtomicUsize>,
        busy: Arc<AtomicUsize>,
        idle: Arc<AtomicUsize>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            run_supervisor_loop(
                MAX_WORKERS,
                Duration::from_millis(20),
                async move || recv_gate(&mut rx).await,
                move |gate| run_worker(gate, Arc::clone(&started)),
                move |is_idle| record_check(is_idle, &busy, &idle),
            )
            .await;
        })
    }

    fn release_all(gates: &[Arc<Notify>]) {
        for gate in gates {
            gate.notify_one();
        }
    }

    async fn enqueue_all(tx: &mpsc::Sender<Arc<Notify>>, gates: &[Arc<Notify>]) {
        for gate in gates {
            tx.send(Arc::clone(gate)).await.unwrap();
        }
    }

    fn busy_at_cap(started: &AtomicUsize, busy: &AtomicUsize) -> bool {
        started.load(Ordering::SeqCst) >= MAX_WORKERS && busy.load(Ordering::SeqCst) >= 2
    }

    #[tokio::test]
    async fn at_capacity_keeps_updater_running_and_reaps_immediately_for_next_accept() {
        let (tx, rx) = mpsc::channel::<Arc<Notify>>(32);
        let started = Arc::new(AtomicUsize::new(0));
        let busy_checks = Arc::new(AtomicUsize::new(0));
        let idle_checks = Arc::new(AtomicUsize::new(0));
        let gates: Vec<_> = (0..=MAX_WORKERS).map(|_| Arc::new(Notify::new())).collect();
        enqueue_all(&tx, &gates).await;
        let runner = spawn_test_loop(
            rx,
            Arc::clone(&started),
            Arc::clone(&busy_checks),
            Arc::clone(&idle_checks),
        );

        let check_busy = || busy_at_cap(&started, &busy_checks);
        wait_for("updater deadlocked at 16 workers", check_busy).await;
        assert_eq!(started.load(Ordering::SeqCst), MAX_WORKERS);

        gates[0].notify_one();
        let check_17th = || started.load(Ordering::SeqCst) > MAX_WORKERS;
        wait_for("17th worker was not accepted", check_17th).await;

        release_all(&gates[1..]);
        let check_idle = || idle_checks.load(Ordering::SeqCst) >= 1;
        wait_for("idle check never fired", check_idle).await;

        drop(tx);
        tokio::time::timeout(Duration::from_secs(1), runner)
            .await
            .unwrap()
            .unwrap();
    }
}
