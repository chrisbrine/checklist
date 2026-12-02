//! Admission and verification for ordered JSON and receipt parts.

use super::framing::{FrameBudget, FrameError, JsonFrame};
use checklist_api::base::limits::{PART_BYTES, STORED_ENVELOPE_BYTES, STORED_ENVELOPE_PARTS};
use ring::digest::{Context, SHA256};
use tokio::sync::OwnedSemaphorePermit;

pub struct StoredParts {
    budget: FrameBudget,
    charge: OwnedSemaphorePermit,
    length: usize,
    part_count: usize,
    next_part: usize,
    expected_digest: [u8; 32],
    digest: Context,
    bytes: Vec<u8>,
}

impl StoredParts {
    /// Reserve the entire declared allocation before requesting part bytes.
    pub fn begin(
        budget: FrameBudget,
        length: usize,
        part_count: usize,
        sha256: [u8; 32],
    ) -> Result<Self, FrameError> {
        if length > STORED_ENVELOPE_BYTES || part_count > STORED_ENVELOPE_PARTS {
            return Err(FrameError::TooLarge);
        }
        if length > part_count * PART_BYTES || part_count > length {
            return Err(FrameError::Length);
        }
        let charge = budget.reserve(length)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(length)
            .map_err(|_| FrameError::Busy)?;
        Ok(Self {
            budget,
            charge,
            length,
            part_count,
            next_part: 0,
            expected_digest: sha256,
            digest: Context::new(&SHA256),
            bytes,
        })
    }

    /// Add one part in ordinal order. A failure consumes the partial reassembly.
    pub fn push(mut self, ordinal: usize, part: &[u8]) -> Result<Self, FrameError> {
        if part.len() > PART_BYTES {
            return Err(FrameError::TooLarge);
        }
        if part.is_empty()
            || ordinal != self.next_part
            || ordinal >= self.part_count
            || part.len() > self.length - self.bytes.len()
        {
            return Err(FrameError::Length);
        }
        self.bytes.extend_from_slice(part);
        self.digest.update(part);
        self.next_part += 1;
        Ok(self)
    }

    pub fn finish(self) -> Result<StoredPayload, FrameError> {
        if self.next_part != self.part_count
            || self.bytes.len() != self.length
            || self.digest.finish().as_ref() != self.expected_digest
        {
            return Err(FrameError::Length);
        }
        Ok(StoredPayload {
            bytes: self.bytes,
            budget: self.budget,
            charge: self.charge,
        })
    }
}

pub struct StoredPayload {
    bytes: Vec<u8>,
    budget: FrameBudget,
    charge: OwnedSemaphorePermit,
}

impl StoredPayload {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Check expanded size and JSON before authorizing a typed decode.
    pub fn into_json(self) -> Result<JsonFrame, FrameError> {
        self.budget.validated_json(self.bytes, self.charge, None)
    }
}
