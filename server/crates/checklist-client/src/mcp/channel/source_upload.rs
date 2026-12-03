use super::source::{CaptureFailure, refusal, stage_failure};
use crate::commands::Digest;
use reqwest::{RequestBuilder, header};
use serde_json::Value;
use std::fs::File;

const SOURCE_LIMIT: u64 = 500 * 1024 * 1024;

pub(super) struct StagedCapture {
    pub(super) size: u64,
    pub(super) digest: Digest,
    file: File,
    details: Value,
}

impl StagedCapture {
    pub(super) fn from_file(file: File, details: Value) -> Result<Self, CaptureFailure> {
        let size = details["bytes"]
            .as_u64()
            .filter(|size| (1..=SOURCE_LIMIT).contains(size))
            .ok_or_else(|| refusal("SOURCE_LIMIT_EXCEEDED"))?;
        if file.metadata().map_err(stage_failure)?.len() != size {
            return Err(refusal("SOURCE_CHANGED"));
        }
        let digest = serde_json::from_value(details["archive_sha256"].clone())
            .map_err(|_| refusal("SOURCE_CAPTURE_FAILED"))?;
        Ok(Self {
            size,
            digest,
            file,
            details,
        })
    }

    pub(super) fn into_upload(self, request: RequestBuilder) -> (RequestBuilder, Value) {
        let request = request
            .header(header::CONTENT_LENGTH, self.size)
            .body(tokio::fs::File::from_std(self.file));
        (request, self.details)
    }
}

#[cfg(test)]
mod tests;
