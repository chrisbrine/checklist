#[derive(Clone, Copy)]
pub enum Read<'a> {
    Projects,
    Resolve,
    Taxonomy(&'a str),
    Policy(&'a str),
    Epics(&'a str),
    Triages(&'a str),
    Tickets(Option<&'a str>),
    Ticket(&'a str, &'a str),
    TicketKey(&'a str, &'a str),
    Attachments(&'a str, &'a str),
    Relations(&'a str, Option<&'a str>),
}

impl<'a> Read<'a> {
    pub fn project(self) -> Option<&'a str> {
        match self {
            Self::Projects | Self::Resolve => None,
            Self::Tickets(project) => project,
            Self::Taxonomy(p)
            | Self::Policy(p)
            | Self::Epics(p)
            | Self::Triages(p)
            | Self::Ticket(p, _)
            | Self::TicketKey(p, _)
            | Self::Attachments(p, _)
            | Self::Relations(p, _) => Some(p),
        }
    }

    pub fn method(self) -> &'static str {
        match self {
            Self::Projects => "project_list",
            Self::Resolve => "project_resolve",
            Self::Taxonomy(_) => "taxonomy_get",
            Self::Policy(_) => "policy_get",
            Self::Epics(_) => "epic_list",
            Self::Triages(_) => "triage_list",
            Self::Tickets(_) => "task_list",
            Self::Ticket(_, _) | Self::TicketKey(_, _) => "task_get",
            Self::Attachments(_, _) => "attachment_list",
            Self::Relations(_, _) => "relation_list",
        }
    }
}
