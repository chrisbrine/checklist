use super::super::id_valid;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Projection {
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
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub project_id: String,
    pub(crate) projection: Projection,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) projections: Vec<Projection>,
}

impl Change {
    pub fn valid(&self) -> bool {
        let classes = &self.projections;
        id_valid(&self.project_id) && (classes.is_empty() || paired(self.projection, classes))
    }
}

fn paired(first: Projection, classes: &[Projection]) -> bool {
    (2..=10).contains(&classes.len())
        && classes.first() == Some(&first)
        && classes.iter().collect::<BTreeSet<_>>().len() == classes.len()
}
