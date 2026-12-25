//! Shared message purpose, expected-response state, and delivery capability vocabulary (Pass 32).

use serde::{Deserialize, Serialize};

/// Structured purpose on ordinary notes (CL-647). Presentation and triage metadata only:
/// agent-authored notes never grant authority, owner approval, or claims.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MessagePurpose {
    StatusUpdate,
    Question,
    Blocker,
    Handoff,
    DependencyReady,
    ReviewReady,
    Decision,
    ActionRequired,
}

impl MessagePurpose {
    #[cfg(test)]
    const ALL: [Self; 8] = [
        Self::StatusUpdate,
        Self::Question,
        Self::Blocker,
        Self::Handoff,
        Self::DependencyReady,
        Self::ReviewReady,
        Self::Decision,
        Self::ActionRequired,
    ];

    pub fn wire(self) -> &'static str {
        match self {
            Self::StatusUpdate => "status_update",
            Self::Question => "question",
            Self::Blocker => "blocker",
            Self::Handoff => "handoff",
            Self::DependencyReady => "dependency_ready",
            Self::ReviewReady => "review_ready",
            Self::Decision => "decision",
            Self::ActionRequired => "action_required",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::StatusUpdate => "Status update",
            Self::Question => "Question",
            Self::Blocker => "Blocker",
            Self::Handoff => "Handoff",
            Self::DependencyReady => "Dependency ready",
            Self::ReviewReady => "Review ready",
            Self::Decision => "Decision",
            Self::ActionRequired => "Action required",
        }
    }

    pub fn from_wire(raw: &str) -> Option<Self> {
        Some(match raw {
            "status_update" => Self::StatusUpdate,
            "question" => Self::Question,
            "blocker" => Self::Blocker,
            "handoff" => Self::Handoff,
            "dependency_ready" => Self::DependencyReady,
            "review_ready" => Self::ReviewReady,
            "decision" => Self::Decision,
            "action_required" => Self::ActionRequired,
            _ => return None,
        })
    }

    pub fn is_attention(self) -> bool {
        matches!(
            self,
            Self::Question
                | Self::Blocker
                | Self::Handoff
                | Self::ReviewReady
                | Self::Decision
                | Self::ActionRequired
        )
    }
}

/// Plain-text fallback preserving purpose and requested action for clients without structured rendering.
pub fn text_fallback(
    purpose: Option<MessagePurpose>,
    action_requested: Option<&str>,
    body: &str,
) -> String {
    let mut header = String::new();
    if let Some(purpose) = purpose {
        header.push('[');
        header.push_str(purpose.label());
        header.push(']');
    }
    if let Some(action) = action_requested.map(str::trim).filter(|s| !s.is_empty()) {
        if !header.is_empty() {
            header.push(' ');
        }
        header.push_str("Action requested: ");
        header.push_str(action);
    }
    if header.is_empty() {
        body.to_owned()
    } else {
        format!("{header}\n\n{body}")
    }
}

/// Lifecycle state of an expected response tracked separately from delivery acknowledgment (CL-649).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedResponseState {
    Pending,
    PartiallyAnswered,
    Answered,
    Resolved,
    Withdrawn,
}

impl ExpectedResponseState {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::PartiallyAnswered => "partially_answered",
            Self::Answered => "answered",
            Self::Resolved => "resolved",
            Self::Withdrawn => "withdrawn",
        }
    }

    pub fn from_wire(raw: &str) -> Option<Self> {
        Some(match raw {
            "pending" => Self::Pending,
            "partially_answered" => Self::PartiallyAnswered,
            "answered" => Self::Answered,
            "resolved" => Self::Resolved,
            "withdrawn" => Self::Withdrawn,
            _ => return None,
        })
    }

    pub fn is_open(self) -> bool {
        matches!(self, Self::Pending | Self::PartiallyAnswered)
    }
}

/// Honest delivery capability preview for one recipient or a prepared route (CL-648).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryCapability {
    PickupOnly,
    NativeNotificationPossible,
    Unavailable,
    Unknown,
}

impl DeliveryCapability {
    pub fn wire(self) -> &'static str {
        match self {
            Self::PickupOnly => "pickup_only",
            Self::NativeNotificationPossible => "native_notification_possible",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purpose_round_trips_wire_and_labels() {
        for purpose in MessagePurpose::ALL {
            assert_eq!(MessagePurpose::from_wire(purpose.wire()), Some(purpose));
            assert!(!purpose.label().is_empty());
        }
        assert!(MessagePurpose::from_wire("owner_approval").is_none());
        assert!(!MessagePurpose::StatusUpdate.is_attention());
        assert!(MessagePurpose::Blocker.is_attention());
        assert!(MessagePurpose::Decision.is_attention());
    }

    #[test]
    fn text_fallback_keeps_purpose_action_and_body_readable() {
        assert_eq!(text_fallback(None, None, "Plain note"), "Plain note");
        assert_eq!(
            text_fallback(Some(MessagePurpose::Blocker), None, "Waiting on DB"),
            "[Blocker]\n\nWaiting on DB"
        );
        assert_eq!(
            text_fallback(
                Some(MessagePurpose::Question),
                Some("Confirm schema shape"),
                "Should we keep JSONB?"
            ),
            "[Question] Action requested: Confirm schema shape\n\nShould we keep JSONB?"
        );
    }

    #[test]
    fn response_states_and_delivery_capabilities_map_cleanly() {
        for state in [
            ExpectedResponseState::Pending,
            ExpectedResponseState::PartiallyAnswered,
            ExpectedResponseState::Answered,
            ExpectedResponseState::Resolved,
            ExpectedResponseState::Withdrawn,
        ] {
            assert_eq!(ExpectedResponseState::from_wire(state.wire()), Some(state));
        }
        assert!(ExpectedResponseState::Pending.is_open());
        assert!(ExpectedResponseState::PartiallyAnswered.is_open());
        assert!(!ExpectedResponseState::Answered.is_open());
        assert!(!ExpectedResponseState::Resolved.is_open());
        assert!(!ExpectedResponseState::Withdrawn.is_open());
        assert_eq!(DeliveryCapability::PickupOnly.wire(), "pickup_only");
        assert_eq!(
            DeliveryCapability::NativeNotificationPossible.wire(),
            "native_notification_possible"
        );
        assert_eq!(DeliveryCapability::Unavailable.wire(), "unavailable");
        assert_eq!(DeliveryCapability::Unknown.wire(), "unknown");
    }
}
