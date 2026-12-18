//! Native attachment selectors. A report is literal data, never a file selector.

use crate::source::failure::{CaptureFailure, refusal, stage_failure};
use checklist_domain::evidence_wire::{
    AssetWireError, stage_refusal_detail, take_external_source_wire, take_source_wire,
};
pub use checklist_domain::evidence_wire::{
    AssetSource, WORKSPACE_ADAPTED, describe_attachment, describe_project_files,
};
use serde_json::{Map, Value};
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

fn map_wire_error(error: AssetWireError) -> CaptureFailure {
    match error {
        AssetWireError::Code(code) => refusal(code),
        AssetWireError::Detailed { code, message, details } => CaptureFailure::RefusedDetailed {
            code: code.into(),
            message,
            details,
        },
    }
}

pub fn take_source(
    args: &mut Map<String, Value>,
    attachment: bool,
) -> Result<(AssetSource, String), CaptureFailure> {
    take_source_wire(args, attachment).map_err(map_wire_error)
}

pub(super) fn take_external_source(
    args: &mut Map<String, Value>,
) -> Result<(String, String), CaptureFailure> {
    take_external_source_wire(args).map_err(map_wire_error)
}

#[cfg(test)]
#[path = "asset_tests.rs"]
mod tests;
