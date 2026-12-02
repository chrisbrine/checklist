//! Bounds and closed wire arguments for media intake and publication.

pub const MAX_ROWS: usize = 2048;
pub const MAX_CAPTURE: usize = 200;
pub const DEFAULT_PAGE: usize = 50;
pub const MAX_PAGE: usize = 200;
pub const MAX_TSV_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;
pub const MAX_SELECTED_BYTES: u64 = 1024 * 1024 * 1024;
// Keep a page within the existing inline response budget even with long source text.
pub const PAGE_BYTES: usize = 512 * 1024;

pub type Rule = &'static str;
pub const INVALID: Rule = "INVALID_INPUT";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Preview,
    Get,
    Revise,
    Confirm,
    Capture,
    PublicationPreview,
    Publish,
}

pub const METHODS: &[Method] = &[
    Method::Preview,
    Method::Get,
    Method::Revise,
    Method::Confirm,
    Method::Capture,
    Method::PublicationPreview,
    Method::Publish,
];

impl Method {
    pub fn name(self) -> &'static str {
        match self {
            Self::Preview => "media_intake_preview",
            Self::Get => "media_intake_get",
            Self::Revise => "media_intake_revise",
            Self::Confirm => "media_intake_confirm",
            Self::Capture => "media_intake_capture",
            Self::PublicationPreview => "media_publication_preview",
            Self::Publish => "media_round_publish",
        }
    }

    pub fn operation(name: &str) -> Option<Self> {
        METHODS
            .iter()
            .copied()
            .find(|method| method.queued() && method.name() == name)
    }

    pub fn queued(self) -> bool {
        matches!(
            self,
            Self::Preview | Self::Confirm | Self::Capture | Self::Publish
        )
    }

    pub fn worker(self) -> bool {
        self != Self::PublicationPreview
    }

    pub fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Preview => &["round_id", "sources", "text", "tsv", "mapping"],
            Self::Get => &["intake_id", "limit", "cursor"],
            Self::Revise => &["intake_id", "expected_revision", "mapping", "resolutions"],
            Self::Confirm => &["intake_id", "expected_revision", "plan_id", "plan_digest"],
            Self::Capture => &["intake_id", "expected_revision", "plan_id", "row_ids"],
            Self::PublicationPreview => &[
                "round_id",
                "limit",
                "cursor",
                "selection_items",
                "selection_cursor",
            ],
            Self::Publish => &[
                "round_id",
                "expected_revision",
                "observed_context_token",
                "items",
                "selection",
            ],
        }
    }
}
