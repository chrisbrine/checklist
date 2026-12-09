use super::{Client, Error, Pipe, Socket};
use ring::digest;
use std::time::Duration;
use tokio::time::Instant;

const FENCE_BYTES: usize = 256 * 1024;
const FENCE_TIME: Duration = Duration::from_millis(1);

struct Body {
    remaining: usize,
    hash: digest::Context,
}

impl Pipe<'_> {
    pub(super) async fn upload(
        &self,
        client: &mut Client,
        garage: &mut Socket,
        initial: &[u8],
    ) -> Result<(), Error> {
        let remaining = usize::try_from(self.admission.grant.bytes)
            .map_err(|_| Error::Integrity)?
            .checked_sub(initial.len())
            .ok_or(Error::Integrity)?;
        let mut body = Body {
            remaining,
            hash: digest::Context::new(&digest::SHA256),
        };
        body.hash.update(initial);
        if remaining == 0 {
            return self.finish_upload(client, garage, initial, body.hash).await;
        }
        self.to_garage(garage, initial).await?;
        while body.remaining > 1 {
            self.upload_ready_batch(client, garage, &mut body).await?;
        }
        // Garage cannot complete the PUT until the digest and buffered tail agree.
        let mut last = [0];
        if self.wait(client.receive(&mut last)).await? != last.len() {
            return Err(Error::Integrity);
        }
        body.hash.update(&last);
        self.finish_upload(client, garage, &last, body.hash).await
    }

    async fn upload_ready_batch(
        &self,
        client: &mut Client,
        garage: &Socket,
        body: &mut Body,
    ) -> Result<(), Error> {
        let count = body.count(self.wait(client.upload_chunk()).await?)?;
        self.wait(garage.wait_output_for(count)).await?;
        self.authority
            .recheck(self.admission, || {
                send_ready(body, client, garage, self.admission.deadline)
            })
            .await
    }

    async fn finish_upload(
        &self,
        client: &mut Client,
        garage: &mut Socket,
        last: &[u8],
        hash: digest::Context,
    ) -> Result<(), Error> {
        if client.has_buffered_plaintext()? || hash.finish().as_ref() != self.admission.grant.sha256
        {
            return Err(Error::Integrity);
        }
        self.to_garage(garage, last).await
    }
}

impl Body {
    fn count(&self, record: &[u8]) -> Result<usize, Error> {
        if record.is_empty() || record.len() > self.remaining {
            return Err(Error::Integrity);
        }
        Ok(record.len().min(self.remaining - 1))
    }
}

fn send_ready(
    body: &mut Body,
    client: &mut Client,
    garage: &Socket,
    deadline: Instant,
) -> Result<(), Error> {
    let until = (Instant::now() + FENCE_TIME).min(deadline);
    let mut budget = FENCE_BYTES;
    // Keep the live primary fence across ready writes; revocation cannot
    // commit within it. Release it before waiting on either socket.
    while budget > 0 && body.remaining > 1 && Instant::now() < until {
        let Some(record) = client.try_upload_chunk(until)? else {
            break;
        };
        let count = body.count(record)?.min(budget);
        if Instant::now() >= until {
            break;
        }
        let wrote = garage.try_send(&record[..count])?;
        body.hash.update(&record[..wrote]);
        client.consume_upload(wrote);
        body.remaining -= wrote;
        budget -= wrote;
        if wrote < count {
            break;
        }
    }
    Ok(())
}
