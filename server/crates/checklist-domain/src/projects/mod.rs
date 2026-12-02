//! Project taxonomy and identity rules shared by the route and persistence fragments.

pub const DEFAULT_STATUSES: [(&str, &str, &str); 7] = [
    ("Queued", "queued", "gray"),
    ("In progress", "active", "blue"),
    ("Review", "review", "purple"),
    ("Blocked", "blocked", "orange"),
    ("Parked", "parked", "gray"),
    ("Done", "done", "green"),
    ("Canceled", "canceled", "gray"),
];

pub fn key_prefix(value: &str) -> Option<String> {
    let prefix = value.to_uppercase();
    if prefix.len() <= 12
        && prefix
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_uppercase)
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    {
        Some(prefix)
    } else {
        None
    }
}

pub fn protected_category(category: &str) -> bool {
    matches!(
        category,
        "queued" | "active" | "review" | "blocked" | "done"
    )
}

pub fn status_category(category: &str) -> bool {
    DEFAULT_STATUSES
        .iter()
        .any(|(_, value, _)| category == *value)
}
