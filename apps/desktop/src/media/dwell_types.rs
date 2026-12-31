//! Types and strict wire parsers for native host visible-dwell media credit (`L337`).
use crate::capabilities::valid_id;
use anyhow::{Result, ensure};
use checklist_desktop_core::DesktopScope;
use checklist_domain::identity::Digest;
use checklist_wire::json_input::decode_unique;
use serde::Deserialize;
use std::time::{Duration, Instant};

pub const MIN_DWELL: Duration = Duration::from_secs(1);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStillProposal {
    project_id: String,
    round_id: String,
    item_id: String,
    target_id: String,
    revision: String,
    reference_id: String,
    version: String,
    sha256: String,
    state: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisibilityState {
    Shown,
    Away,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StillProposal {
    pub key: CreditKey,
    pub state: VisibilityState,
}

impl StillProposal {
    pub fn parse(raw: &str, scope: &DesktopScope) -> Result<Self> {
        let input: RawStillProposal = decode_unique(raw.as_bytes())?;
        ensure!(
            valid_id(&input.project_id) && scope.allows_project(Some(&input.project_id)),
            "unauthorized media still project"
        );
        for id in [
            &input.round_id,
            &input.item_id,
            &input.target_id,
            &input.reference_id,
        ] {
            ensure!(valid_id(id), "invalid media target identifier");
        }
        let revision = parse_positive_i64(&input.revision)?;
        let version = parse_positive_i64(&input.version)?;
        ensure!(
            Digest::valid_hex(&input.sha256, 64),
            "invalid media original digest"
        );
        let state = match input.state.as_str() {
            "shown" => VisibilityState::Shown,
            "away" => VisibilityState::Away,
            _ => anyhow::bail!("invalid visibility state"),
        };
        Ok(Self {
            key: CreditKey {
                project_id: input.project_id,
                round_id: input.round_id,
                item_id: input.item_id,
                target_id: input.target_id,
                revision,
                reference_id: input.reference_id,
                version,
                sha256: input.sha256,
            },
            state,
        })
    }
}

fn parse_positive_i64(raw: &str) -> Result<i64> {
    let parsed = raw.parse::<i64>()?;
    ensure!(parsed > 0 && parsed.to_string() == raw, "invalid version");
    Ok(parsed)
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct OriginalKey {
    pub project_id: String,
    pub round_id: String,
    pub item_id: String,
    pub target_id: String,
    pub reference_id: String,
    pub version: i64,
    pub sha256: String,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct CreditKey {
    pub project_id: String,
    pub round_id: String,
    pub item_id: String,
    pub target_id: String,
    pub revision: i64,
    pub reference_id: String,
    pub version: i64,
    pub sha256: String,
}

impl CreditKey {
    pub fn original(&self) -> OriginalKey {
        OriginalKey {
            project_id: self.project_id.clone(),
            round_id: self.round_id.clone(),
            item_id: self.item_id.clone(),
            target_id: self.target_id.clone(),
            reference_id: self.reference_id.clone(),
            version: self.version,
            sha256: self.sha256.clone(),
        }
    }

    pub(super) fn slot(&self) -> SlotKey {
        SlotKey {
            project_id: self.project_id.clone(),
            round_id: self.round_id.clone(),
            item_id: self.item_id.clone(),
            reference_id: self.reference_id.clone(),
        }
    }

    pub(super) fn replaced_by(&self, next: &Self) -> bool {
        let same_item = self.project_id == next.project_id
            && self.round_id == next.round_id
            && self.item_id == next.item_id;
        if !same_item {
            return false;
        }
        let item_replaced = self.target_id != next.target_id || self.revision != next.revision;
        let ref_replaced = self.reference_id == next.reference_id
            && (self.version != next.version || self.sha256 != next.sha256);
        item_replaced || ref_replaced
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct SlotKey {
    pub project_id: String,
    pub round_id: String,
    pub item_id: String,
    pub reference_id: String,
}

#[derive(Clone, Debug)]
pub(super) struct ActiveDwell {
    pub key: CreditKey,
    pub started_at: Option<Instant>,
    pub required: Option<Duration>,
    pub motion: MotionKind,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WindowVisibility {
    pub visible: bool,
    pub focused: bool,
    pub occluded: bool,
    pub minimized: bool,
}

impl WindowVisibility {
    pub fn from_flags(visible: bool, focused: bool, minimized: bool, zero_size: bool) -> Self {
        Self {
            visible,
            focused,
            occluded: false,
            minimized: minimized || zero_size,
        }
    }

    pub fn inspectable(self, session_locked: bool, app_occluded: bool) -> bool {
        !session_locked
            && !app_occluded
            && self.visible
            && self.focused
            && !self.occluded
            && !self.minimized
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MotionKind {
    Still,
    MovingLoop {
        loop_duration: Duration,
        playing: bool,
        explicit_play: bool,
    },
}

impl MotionKind {
    pub(super) fn required_dwell(self, reduce_motion: bool) -> Option<Duration> {
        match self {
            // Reduce Motion must never block still image dwell credit.
            Self::Still => Some(MIN_DWELL),
            Self::MovingLoop {
                loop_duration,
                playing,
                explicit_play,
            } => {
                if !playing || (reduce_motion && !explicit_play) {
                    return None;
                }
                Some(loop_duration.max(MIN_DWELL))
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum ProposalOutcome {
    Away {
        credited: bool,
    },
    NeedsVerification {
        key: CreditKey,
        cached_motion: Option<MotionKind>,
    },
    DwellActive {
        deadline: Duration,
        credited: bool,
    },
    WaitingForVisibility {
        credited: bool,
    },
}
