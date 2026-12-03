#[derive(Clone, Copy)]
pub enum HistorySubject<'a> {
    Task(&'a str),
    Triage(&'a str),
    Epic(&'a str),
    Conversation(&'a str),
    Project,
    Backup,
}

impl<'a> HistorySubject<'a> {
    pub fn parts(self, project: &'a str) -> (&'static str, &'a str) {
        match self {
            Self::Task(id) => ("task", id),
            Self::Triage(id) => ("triage", id),
            Self::Epic(id) => ("epic", id),
            Self::Conversation(id) => ("conversation", id),
            Self::Project => ("project", project),
            Self::Backup => ("backup", project),
        }
    }
}

pub struct HistoryQuery<'a> {
    pub project: &'a str,
    pub subject: HistorySubject<'a>,
    pub after: Option<&'a str>,
    pub limit: Option<i64>,
}
