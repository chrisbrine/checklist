//! Pure callable `next_read`, `action_template`, `missing_inputs`, and
//! `judgment_needed` builders for `my_work` recommendations (CL-722).

mod attempts;
mod capabilities;
mod claimable;
mod cleanup;
mod delivery;
mod model;
mod recommend;
mod templates;
#[cfg(test)]
mod tests;
mod waits;
mod work;

pub use capabilities::CallerCapabilities;
pub use delivery::{format_attention_delivery, format_delivery_row};
pub use model::continuation_read;
pub use recommend::{format_idle, format_incomplete_scan, format_recommended_next_step};
pub use waits::{claim_wait_rows, coordination_wait_rows};
pub use work::enrich_section;
