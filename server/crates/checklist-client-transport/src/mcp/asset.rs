//! Native attachment selectors. A report is literal data, never a file selector.

use crate::source::failure::{CaptureFailure, stage_failure};
use checklist_domain::evidence_wire::stage_refusal_detail;
pub use checklist_domain::evidence_wire::{
    AssetSource, WORKSPACE_ADAPTED, describe_attachment, describe_project_files,
};
#[cfg(test)]
use serde_json::json;
use std::io;

pub fn attachment_stage_failure(error: io::Error) -> CaptureFailure {
    let failure = stage_failure(error);
    let CaptureFailure::Refused(code) = &failure else {
        return failure;
    };
    match stage_refusal_detail(code) {
        Some((code, message, details)) => CaptureFailure::RefusedDetailed {
            code: code.into(),
            message,
            details,
        },
        None => failure,
    }
}

#[cfg(test)]
#[path = "asset_tests.rs"]
mod tests;
