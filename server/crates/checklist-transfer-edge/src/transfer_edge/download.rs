use super::{CHUNK_BYTES, Client, Error, Pipe, Socket, client_response};
use std::time::Duration;
use tokio::{io::AsyncReadExt, time::Instant};

const FENCE_BYTES: usize = 256 * 1024;
const FENCE_TIME: Duration = Duration::from_millis(2);

impl Pipe<'_> {
    pub(super) async fn send_download(
        &self,
        garage: &mut Socket,
        client: &mut Client,
        headers: &[u8],
        trailing: &[u8],
    ) -> Result<(), Error> {
        let bytes = self.admission.grant.bytes;
        if trailing.len() as u64 > bytes {
            return self
                .to_client(client, client_response(Error::Backend))
                .await;
        }
        if bytes == 0 {
            return self.finish_empty(garage, client, headers).await;
        }
        self.to_client(client, headers).await?;
        self.download(garage, client, trailing).await
    }

    async fn finish_empty(
        &self,
        garage: &mut Socket,
        client: &mut Client,
        headers: &[u8],
    ) -> Result<(), Error> {
        match self.expect_eof(garage).await {
            Ok(()) => self.to_client(client, headers).await,
            Err(Error::Integrity) => {
                self.to_client(client, client_response(Error::Backend))
                    .await
            }
            Err(err) => Err(err),
        }
    }

    async fn download(
        &self,
        garage: &mut Socket,
        client: &mut Client,
        initial: &[u8],
    ) -> Result<(), Error> {
        let mut remaining = self
            .admission
            .grant
            .bytes
            .checked_sub(initial.len() as u64)
            .ok_or(Error::Integrity)?;
        if remaining == 0 {
            self.expect_eof(garage).await?;
            return self.to_client(client, initial).await;
        }
        self.to_client(client, initial).await?;
        while remaining > 1 {
            self.download_ready_batch(garage, client, &mut remaining)
                .await?;
        }
        let mut last = [0];
        let count = self
            .wait(async { garage.read(&mut last).await.map_err(|_| Error::Backend) })
            .await?;
        if count != 1 {
            return Err(Error::Integrity);
        }
        self.expect_eof(garage).await?;
        self.to_client(client, &last).await
    }

    async fn download_ready_batch(
        &self,
        garage: &Socket,
        client: &mut Client,
        remaining: &mut u64,
    ) -> Result<(), Error> {
        self.wait(garage.wait_readable()).await?;
        self.wait(client.socket.wait_output()).await?;
        self.authority
            .recheck(self.admission, || {
                forward_ready(garage, client, remaining, self.admission.deadline)
            })
            .await?;
        if client.wants_write() {
            self.flush_client(client).await?;
        }
        Ok(())
    }

    pub(super) async fn expect_eof(&self, garage: &mut Socket) -> Result<(), Error> {
        let mut extra = [0];
        let count = self
            .wait(async { garage.read(&mut extra).await.map_err(|_| Error::Backend) })
            .await?;
        if count == 0 {
            Ok(())
        } else {
            Err(Error::Integrity)
        }
    }
}

fn client_ready(client: &mut Client) -> Result<bool, Error> {
    if client.wants_write() {
        client.try_flush()?;
        if client.wants_write() {
            return Ok(false);
        }
    }
    client.socket.has_output_room()
}

fn forward_ready(
    garage: &Socket,
    client: &mut Client,
    remaining: &mut u64,
    deadline: Instant,
) -> Result<(), Error> {
    let until = (Instant::now() + FENCE_TIME).min(deadline);
    let mut budget = FENCE_BYTES;
    let mut buf = [0u8; CHUNK_BYTES];
    // Keep the live primary fence across ready writes; revocation cannot
    // commit within it. Release it before waiting on either socket.
    while budget > 0 && *remaining > 1 && Instant::now() < until {
        if !client_ready(client)? {
            break;
        }
        let cap = CHUNK_BYTES
            .min(budget)
            .min(usize::try_from(*remaining - 1).unwrap_or(CHUNK_BYTES));
        let Some(n) = garage.try_read(&mut buf[..cap])? else {
            break;
        };
        if n == 0 {
            return Err(Error::Integrity);
        }
        *remaining -= n as u64;
        budget -= n;
        client.queue(&buf[..n])?;
        client.try_flush()?;
    }
    Ok(())
}
