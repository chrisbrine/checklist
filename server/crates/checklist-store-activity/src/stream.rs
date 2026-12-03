use checklist_domain::identity::Digest;

pub enum Start<'a> {
    Now,
    Resume(&'a str),
    Live(&'a str),
}

pub struct EventPage {
    /// Complete SSE frames with independently resumable boundaries.
    pub body: String,
    pub cursor: String,
    pub caught_up: bool,
    pub authority: Digest,
}
