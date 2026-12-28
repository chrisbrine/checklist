//! Portable Overview, Summary and extended Project Info wire DTOs and decoders.

mod decode;
mod dto;
mod project;
mod validate;

#[cfg(test)]
mod tests;

pub use decode::{
    decode_project_info, decode_workspace_overview, decode_workspace_overview_group,
    decode_workspace_summary,
};
pub use dto::{
    ActiveAttemptRow, GroupPage, OverviewEnvelope, OverviewGroups, OverviewRequestRow,
    OverviewSummaryEnvelope, OverviewSummaryPage, OverviewTicketRow, ProjectCountRow, ProjectInfo,
    RecentReviewRow,
};
pub use project::symbol_valid;
