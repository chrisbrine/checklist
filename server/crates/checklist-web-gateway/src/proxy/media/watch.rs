use super::{BAD_GATEWAY, control};
use axum::http::StatusCode;
use reqwest::RequestBuilder;
use std::time::Duration;
use tokio::{
    sync::watch,
    task::JoinHandle,
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;

const FRESH: Duration = Duration::from_secs(5);
const FRAME: &[u8] = b"ok\n";
const MAX_CHUNK: usize = FRAME.len() * 64;

pub(super) struct Authority {
    stream: Feed,
    first: Instant,
}

pub(super) struct Watch {
    updated: watch::Receiver<Instant>,
    pub invalid: CancellationToken,
    task: JoinHandle<()>,
}

impl Authority {
    pub(super) async fn start(request: RequestBuilder) -> Result<Self, StatusCode> {
        let reply = request.send().await.map_err(|_| BAD_GATEWAY)?;
        control::success(&reply, "application/vnd.checklist.media-authority")?;
        let mut stream = Feed { reply, partial: 0 };
        if !timeout(FRESH, stream.next()).await.unwrap_or(false) {
            return Err(BAD_GATEWAY);
        }
        Ok(Self {
            stream,
            first: Instant::now(),
        })
    }

    pub(super) fn monitor(self, delivery: Delivery) -> Watch {
        let (update, updated) = watch::channel(self.first);
        let invalid = CancellationToken::new();
        let task = tokio::spawn(drive(self.stream, delivery, update, invalid.clone()));
        Watch {
            updated,
            invalid,
            task,
        }
    }
}

pub(super) struct Delivery {
    pub stopping: CancellationToken,
    pub revoked: CancellationToken,
    pub close_connection: CancellationToken,
    pub deadline: Instant,
}

async fn drive(
    mut feed: Feed,
    delivery: Delivery,
    update: watch::Sender<Instant>,
    invalid: CancellationToken,
) {
    while next_check(&mut feed, &delivery).await {
        update.send_replace(Instant::now());
    }
    invalid.cancel();
    delivery.close_connection.cancel();
}

async fn next_check(feed: &mut Feed, delivery: &Delivery) -> bool {
    tokio::select! {
        biased;
        () = delivery.stopping.cancelled() => false,
        () = delivery.revoked.cancelled() => false,
        () = tokio::time::sleep_until(delivery.deadline) => false,
        _next = timeout(FRESH, feed.next()) => _next.unwrap_or(false),
    }
}

impl Watch {
    pub(super) fn fresh(&self) -> bool {
        !self.invalid.is_cancelled() && self.updated.borrow().elapsed() < FRESH
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Feed {
    reply: reqwest::Response,
    partial: usize,
}

impl Feed {
    async fn next(&mut self) -> bool {
        while let Ok(Some(chunk)) = self.reply.chunk().await {
            match heartbeat(&mut self.partial, &chunk) {
                Ok(true) => return true,
                Ok(false) => (),
                Err(()) => return false,
            }
        }
        false
    }
}

fn heartbeat(cursor: &mut usize, chunk: &[u8]) -> Result<bool, ()> {
    if chunk.len() > MAX_CHUNK {
        return Err(());
    }
    let mut complete = false;
    for &byte in chunk {
        if byte != FRAME[*cursor] {
            return Err(());
        }
        *cursor = (*cursor + 1) % FRAME.len();
        complete |= *cursor == 0;
    }
    Ok(complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heartbeat_admits_coalesced_and_split_frames_and_rejects_oversized_or_corrupt() {
        let mut cursor = 0;
        assert_eq!(heartbeat(&mut cursor, b"ok\nok\nok\n"), Ok(true));
        assert_eq!(cursor, 0);

        let full = FRAME.repeat(64);
        assert_eq!(full.len(), MAX_CHUNK);
        assert_eq!(heartbeat(&mut cursor, &full), Ok(true));
        assert_eq!(cursor, 0);

        assert_eq!(heartbeat(&mut cursor, b"o"), Ok(false));
        assert_eq!(heartbeat(&mut cursor, b"k"), Ok(false));
        assert_eq!(heartbeat(&mut cursor, b"\nok\no"), Ok(true));
        assert_eq!(cursor, 1);
        assert_eq!(heartbeat(&mut cursor, b"k\n"), Ok(true));
        assert_eq!(cursor, 0);

        let too_big = FRAME.repeat(65);
        assert_eq!(heartbeat(&mut cursor, &too_big), Err(()));
        assert_eq!(heartbeat(&mut cursor, b"ok\nno\n"), Err(()));
    }
}
