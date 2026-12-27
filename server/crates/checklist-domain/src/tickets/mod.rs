//! Invariants used by ticket writes and projections.

pub fn closing(category: &str) -> bool {
    matches!(category, "done" | "completed" | "canceled" | "cancelled")
}

pub fn protected_transition(category: &str) -> bool {
    matches!(category, "active" | "review" | "done" | "completed")
}

pub fn action_category(action: &str) -> Option<&'static str> {
    match action {
        "queue" | "reopen" => Some("queued"),
        "defer" => Some("parked"),
        "block" => Some("blocked"),
        "cancel" => Some("canceled"),
        _ => None,
    }
}

pub fn pickup_eligible(queue: bool, readiness: &str, category: &str, blocked: bool) -> bool {
    queue && readiness == "ready" && matches!(category, "queued" | "blocked") && !blocked
}

pub fn readiness_target_error(target: &str, brief: &str, superseded: bool) -> Option<&'static str> {
    match target {
        "draft" => None,
        "ready" if brief.trim().is_empty() => Some("NOT_READY"),
        "ready" if superseded => Some("TASK_SUPERSEDED"),
        "ready" => None,
        _ => Some("INVALID_INPUT"),
    }
}

pub fn relation_kind(kind: &str) -> bool {
    matches!(kind, "depends_on" | "follow_up_of" | "parent_child" | "related_to" | "duplicate_of")
}
