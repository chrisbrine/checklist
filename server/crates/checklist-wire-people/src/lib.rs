//! Portable Agents work-view, Received and Activity wire DTOs and decoders.

mod decode;
mod dto;

#[cfg(test)]
mod tests;

pub use decode::{
    decode_agent_received, decode_agents, decode_agents_roster, decode_workspace_activity,
};
pub use dto::{
    ActivityData, ActivityPage, ActivityRow, AgentWork, ComputerWork, ReceivedWork, StatedRole,
    WorkItem,
};
