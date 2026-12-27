use super::super::id_valid;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Projection {
    Projects,
    Tickets,
    Triages,
    Epics,
    Policy,
    Taxonomy,
    NeedsYou,
    Agents,
    Received,
    History,
    Media,
    Integration,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TicketChange {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

impl TicketChange {
    pub fn valid(&self) -> bool {
        id_valid(&self.id)
            && self.revision.as_deref().is_none_or(|rev| {
                rev.parse::<i64>()
                    .is_ok_and(|n| n > 0 && rev == n.to_string())
            })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub project_id: String,
    pub projection: Projection,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projections: Vec<Projection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tickets: Vec<TicketChange>,
}

impl Change {
    pub fn is_installation_integration(&self) -> bool {
        self.project_id.is_empty()
            && self.projection == Projection::Integration
            && self.projections.is_empty()
            && self.tickets.is_empty()
    }

    pub fn valid(&self) -> bool {
        if self.is_installation_integration() {
            return true;
        }
        let classes = &self.projections;
        id_valid(&self.project_id)
            && (classes.is_empty() || paired(self.projection, classes))
            && ticket_changes_valid(&self.tickets)
    }
}

fn ticket_changes_valid(tickets: &[TicketChange]) -> bool {
    if tickets.len() > 50 {
        return false;
    }
    let mut seen = BTreeSet::new();
    tickets
        .iter()
        .all(|item| item.valid() && seen.insert(item.id.as_str()))
}

fn paired(first: Projection, classes: &[Projection]) -> bool {
    (2..=12).contains(&classes.len())
        && classes.first() == Some(&first)
        && classes.iter().collect::<BTreeSet<_>>().len() == classes.len()
}
