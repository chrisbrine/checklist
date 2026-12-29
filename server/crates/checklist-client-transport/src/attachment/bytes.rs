use super::{Broker, Lease, Result};
use crate::LocalStream;
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_domain::identity::Digest;
use ring::digest::{Context, SHA256};
use serde_json::{Value, json};
use std::ops::Range;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{Instant, timeout_at},
};

const INLINE_LIMIT: u64 = 64 * 1024;

enum Sink {
    Inline(Vec<u8>),
    File(LocalStream, String),
}

pub(super) struct Output {
    sink: Sink,
    wanted: Range<u64>,
    all: Context,
    selected: Context,
    saved: u64,
}

impl Output {
    pub(super) fn new(broker: &impl Broker, wanted: Range<u64>, deadline: Instant) -> Result<Self> {
        let length = wanted.end - wanted.start;
        let sink = if length <= INLINE_LIMIT {
            Sink::Inline(Vec::with_capacity(length as usize))
        } else {
            let (stream, path) = broker
                .file(length, deadline)
                .map_err(|_| "FILE_ACCESS_REQUIRED")?;
            Sink::File(stream, path)
        };
        Ok(Self {
            sink,
            wanted,
            all: Context::new(&SHA256),
            selected: Context::new(&SHA256),
            saved: 0,
        })
    }

    pub(super) async fn append(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        self.all.update(bytes);
        let len = bytes.len() as u64;
        let start = self.wanted.start.saturating_sub(offset).min(len) as usize;
        let end = self.wanted.end.saturating_sub(offset).min(len) as usize;
        let selected = &bytes[start..end];
        self.selected.update(selected);
        self.saved += selected.len() as u64;
        match &mut self.sink {
            Sink::Inline(content) => content.extend_from_slice(selected),
            Sink::File(stream, _) => stream
                .write_all(selected)
                .await
                .map_err(|_| "FILE_ACCESS_REQUIRED")?,
        }
        Ok(())
    }

    pub(super) fn verify(self, lease: &Lease) -> Result<VerifiedOutput> {
        if self.saved != self.wanted.end - self.wanted.start
            || self.all.finish().as_ref() != lease.sha256.as_bytes()
        {
            return Err("ATTACHMENT_HASH_MISMATCH".into());
        }
        let sha256 = Digest::from_slice(self.selected.finish().as_ref()).expect("SHA-256 length");
        Ok(VerifiedOutput {
            sink: self.sink,
            length: self.saved,
            sha256,
        })
    }

    pub(super) fn verify_chunk(self, expected: Digest) -> Result<VerifiedOutput> {
        if self.saved != self.wanted.end - self.wanted.start {
            return Err("ATTACHMENT_HASH_MISMATCH".into());
        }
        let sha256 = Digest::from_slice(self.selected.finish().as_ref()).expect("SHA-256 length");
        if sha256 != expected {
            return Err("ATTACHMENT_HASH_MISMATCH".into());
        }
        Ok(VerifiedOutput {
            sink: self.sink,
            length: self.saved,
            sha256,
        })
    }
}

pub(super) struct VerifiedOutput {
    sink: Sink,
    length: u64,
    sha256: Digest,
}

impl VerifiedOutput {
    pub(super) async fn publish(self, broker: &impl Broker, deadline: Instant) -> Result<Value> {
        let Self {
            sink,
            length,
            sha256,
        } = self;
        match sink {
            Sink::Inline(bytes) => Ok(inline(bytes, length, sha256)),
            Sink::File(mut stream, path) => {
                broker
                    .verify_workspace()
                    .map_err(|_| "FILE_ACCESS_REQUIRED")?;
                timeout_at(deadline, publish(&mut stream))
                    .await
                    .map_err(|_| "ATTACHMENT_DOWNLOAD_TIMEOUT")??;
                Ok(json!({"encoding":"file","path":path,"length":length,"sha256":sha256}))
            }
        }
    }
}

fn inline(bytes: Vec<u8>, length: u64, sha256: Digest) -> Value {
    match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => {
            json!({"encoding":"utf-8","text":text,"length":length,"sha256":sha256})
        }
        other => {
            let bytes = other.map_or_else(|error| error.into_bytes(), String::into_bytes);
            json!({"encoding":"base64","base64":STANDARD.encode(bytes),"length":length,"sha256":sha256})
        }
    }
}

async fn publish(stream: &mut LocalStream) -> Result<()> {
    let mut reply = [0];
    stream
        .write_all(&[1])
        .await
        .map_err(|_| "FILE_ACCESS_REQUIRED")?;
    stream
        .read_exact(&mut reply)
        .await
        .map_err(|_| "FILE_ACCESS_REQUIRED")?;
    if reply != [1] {
        return Err("FILE_ACCESS_REQUIRED".into());
    }
    Ok(())
}
