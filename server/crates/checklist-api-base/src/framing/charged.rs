use super::{FrameBudget, FrameError};
use crate::limits::KIB;
use serde::Serialize;
use std::io::{self, Write};
use tokio::sync::OwnedSemaphorePermit;

pub const PROJECTION_CHUNK_BYTES: usize = 16 * KIB;

pub struct ChargedWriter<'a> {
    budget: Option<&'a FrameBudget>,
    bytes: Vec<u8>,
    permit: Option<OwnedSemaphorePermit>,
    max: usize,
    chunk: usize,
    initial_cap: usize,
    error: Option<FrameError>,
}

impl<'a> ChargedWriter<'a> {
    pub fn new(
        budget: Option<&'a FrameBudget>,
        max: usize,
        initial_chunk: usize,
    ) -> Result<Self, FrameError> {
        Self::with_hint(budget, max, initial_chunk, 0)
    }
    pub fn with_hint(
        budget: Option<&'a FrameBudget>,
        max: usize,
        initial_chunk: usize,
        hint: usize,
    ) -> Result<Self, FrameError> {
        let chunk = initial_chunk.max(1);
        let initial_cap = hint.max(chunk).min(max).max(1);
        let permit = budget
            .map(|b| {
                let chunked = initial_cap.next_multiple_of(chunk).min(max);
                b.reserve(chunked).or_else(|_| b.reserve(initial_cap))
            })
            .transpose()?;
        Ok(Self {
            budget,
            bytes: Vec::new(),
            permit,
            max,
            chunk,
            initial_cap,
            error: None,
        })
    }
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }
    pub fn error(&self) -> Option<FrameError> {
        self.error
    }
    pub fn push(&mut self, data: &[u8]) -> Result<(), FrameError> {
        self.write_all(data)
            .map_err(|_| self.error.unwrap_or(FrameError::TooLarge))
    }
    pub fn push_json<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), FrameError> {
        serde_json::to_writer(&mut *self, value)
            .map_err(|_| self.error.unwrap_or(FrameError::TooLarge))
    }
    fn append(&mut self, data: &[u8]) -> Result<usize, FrameError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if data.len() > self.max.saturating_sub(self.bytes.len()) {
            return Err(FrameError::TooLarge);
        }
        let (needed, cap) = (self.bytes.len() + data.len(), self.bytes.capacity());
        if needed > cap {
            let floor = usize::from(cap == 0) * self.initial_cap;
            self.grow(
                cap,
                needed.max(cap.saturating_mul(2)).max(floor).min(self.max),
            )?;
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }
    fn grow(&mut self, cap: usize, target: usize) -> Result<(), FrameError> {
        let Some(budget) = self.budget else {
            return self
                .bytes
                .try_reserve_exact(target - self.bytes.len())
                .map_err(|_| FrameError::Busy);
        };
        let held = self
            .permit
            .as_ref()
            .map_or(0, OwnedSemaphorePermit::num_permits);
        let extra = (target > held)
            .then(|| {
                let chunked = target.next_multiple_of(self.chunk).min(self.max);
                budget
                    .reserve(chunked - held)
                    .or_else(|_| budget.reserve(target - held))
            })
            .transpose()?;
        let total = held + extra.as_ref().map_or(0, OwnedSemaphorePermit::num_permits);
        let moving = (cap > 0 && cap + target > total)
            .then(|| budget.reserve(cap + target - total))
            .transpose()?;
        let reserved = self.bytes.try_reserve_exact(target - self.bytes.len());
        drop(moving);
        reserved.map_err(|_| FrameError::Busy)?;
        let merge = |slot: &mut Option<OwnedSemaphorePermit>, p| match slot {
            Some(h) => h.merge(p),
            None => *slot = Some(p),
        };
        if let Some(extra) = extra {
            merge(&mut self.permit, extra);
        }
        let held = self
            .permit
            .as_ref()
            .map_or(0, OwnedSemaphorePermit::num_permits);
        if self.bytes.capacity() > held {
            merge(
                &mut self.permit,
                budget.reserve(self.bytes.capacity() - held)?,
            );
        }
        Ok(())
    }
    pub fn finish(
        mut self,
        shrink_over: Option<usize>,
    ) -> Result<(Vec<u8>, Option<OwnedSemaphorePermit>), FrameError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        self.shrink_if_over(shrink_over);
        let cap = self.bytes.capacity().max(1);
        let permit = self.permit.take().map(|mut p| p.split(cap).unwrap_or(p));
        Ok((self.bytes, permit))
    }
    fn shrink_if_over(&mut self, shrink_over: Option<usize>) {
        if shrink_over.is_none_or(|t| self.bytes.len() <= t)
            || self.bytes.capacity() <= self.bytes.len()
        {
            return;
        }
        let moving = self
            .budget
            .and_then(|b| b.reserve(self.bytes.capacity()).ok());
        if self.budget.is_none() || moving.is_some() {
            self.bytes.shrink_to_fit();
        }
        drop(moving);
    }
}

impl io::Write for ChargedWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.append(data).map_err(|error| {
            self.error.get_or_insert(error);
            (self.bytes, self.permit) = (Vec::new(), None);
            let kind = match error {
                FrameError::Busy => io::ErrorKind::WouldBlock,
                _ => io::ErrorKind::Other,
            };
            io::Error::new(kind, "charged output write failed")
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
