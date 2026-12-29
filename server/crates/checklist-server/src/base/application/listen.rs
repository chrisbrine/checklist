use super::{BrowserWakes, PgPool, watch};
use checklist_store_activity_service::events::{Wake, WakeListener};
use std::time::Duration;
use tokio::{task::JoinHandle, time::sleep};

pub(super) fn start(
    pool: PgPool,
    notify: watch::Sender<()>,
    web_enabled: bool,
) -> (Vec<JoinHandle<()>>, watch::Receiver<Option<u64>>) {
    let (browser_wakes, receiver) = BrowserWakes::new();
    let mut tasks = vec![tokio::spawn(run(pool.clone(), notify))];
    if web_enabled {
        tasks.push(tokio::spawn(browser(pool, browser_wakes)));
    }
    (tasks, receiver)
}

async fn run(pool: PgPool, notify: watch::Sender<()>) {
    loop {
        notify.send_replace(());
        if let Ok(mut listener) = WakeListener::connect_pool(&pool).await {
            listen_connected(&mut listener, &notify).await;
        }
        sleep(Duration::from_secs(1)).await;
    }
}

async fn listen_connected(listener: &mut WakeListener, notify: &watch::Sender<()>) {
    notify.send_replace(());
    while matches!(listener.next().await, Ok(Wake::Changes | Wake::Jobs)) {
        notify.send_replace(());
    }
}

async fn browser(pool: PgPool, mut wakes: BrowserWakes) {
    loop {
        if let Ok(mut listener) = WakeListener::connect_browser_pool(&pool).await {
            wakes.connected();
            browser_connected(&mut listener, &wakes).await;
            wakes.disconnected();
        }
        sleep(Duration::from_secs(1)).await;
    }
}

async fn browser_connected(listener: &mut WakeListener, wakes: &BrowserWakes) {
    while matches!(listener.next().await, Ok(Wake::BrowserAuthority)) {
        wakes.authority_changed();
    }
}
