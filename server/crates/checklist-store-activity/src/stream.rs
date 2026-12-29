use crate::Cursor;
use checklist_domain::identity::{Digest, identifier_valid};
use checklist_store_core::Error;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const MAX_TICKET_DELTAS: usize = 50;

pub fn ticket_deltas(
    projections: &[String],
    ticket_ids: Option<&[String]>,
    entity_revision: Option<i64>,
) -> Vec<(String, Option<i64>)> {
    if !projections.iter().any(|name| name == "tickets") {
        return Vec::new();
    }
    let Some(ids) = ticket_ids else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut valid = Vec::with_capacity(ids.len().min(MAX_TICKET_DELTAS));
    for id in ids {
        if !identifier_valid(id) || !seen.insert(id.as_str()) {
            continue;
        }
        if valid.len() >= MAX_TICKET_DELTAS {
            return Vec::new();
        }
        valid.push(id.clone());
    }
    let rev = (valid.len() == 1)
        .then(|| entity_revision.filter(|rev| *rev > 0))
        .flatten();
    valid.into_iter().map(|id| (id, rev)).collect()
}

pub fn ticket_deltas_json(tickets: &[(String, Option<i64>)]) -> Value {
    Value::Array(
        tickets
            .iter()
            .map(|(id, rev)| match rev {
                Some(rev) => json!({"id": id, "revision": rev.to_string()}),
                None => json!({"id": id}),
            })
            .collect(),
    )
}

pub enum Start<'a> {
    Now,
    Resume(&'a str),
    Live(&'a str),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ObservedEvents {
    pub epoch: i64,
    pub after: i64,
    pub head: i64,
    pub has_global: bool,
    pub projects: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StreamWakeScope {
    pub epoch: i64,
    pub head: i64,
    pub position: i64,
    pub watched_projects: Option<Vec<String>>,
    pub observed_batch: Option<ObservedEvents>,
}

pub struct EventPage {
    /// Complete SSE frames with independently resumable boundaries.
    pub body: String,
    pub cursor: String,
    pub caught_up: bool,
    pub authority: Digest,
    pub wake_scope: StreamWakeScope,
}

/// Bounded SSE frame accumulator with capped geometric growth and wake-scope tracking.
#[derive(Default)]
pub struct PageBuffer {
    body: String,
    observed_global: bool,
    observed_projects: BTreeSet<String>,
}

impl PageBuffer {
    pub fn record_observed(&mut self, project: Option<&str>) {
        if let Some(id) = project {
            self.observed_projects.insert(id.to_owned());
        } else {
            self.observed_global = true;
        }
    }

    pub fn push_wire(&mut self, wire: &str, reserved: usize, max_bytes: usize) -> Option<bool> {
        if wire.len() + reserved > max_bytes {
            return None;
        }
        if self.body.len() + wire.len() + reserved > max_bytes {
            return Some(false);
        }
        let needed = self.body.len() + wire.len();
        if needed > self.body.capacity() {
            let target = needed
                .max(self.body.capacity().saturating_mul(2))
                .min(max_bytes);
            self.body.reserve_exact(target - self.body.len());
        }
        self.body.push_str(wire);
        Some(true)
    }

    pub fn finish_page(
        mut self,
        cursor: &Cursor<'_>,
        (epoch, after, head, position, last_sent): (i64, i64, i64, i64, i64),
        (browser, replaying, complete_observation): (bool, bool, bool),
        (mut token, resume, authority, watched_projects): (
            Option<String>,
            &str,
            Digest,
            Option<Vec<String>>,
        ),
    ) -> Result<EventPage, Error> {
        if position > last_sent {
            let sealed = cursor.seal(position)?;
            self.push_checkpoint(browser, &sealed);
            token = Some(sealed);
        }
        let caught_up = position == head;
        if replaying && caught_up {
            let sealed = match token {
                Some(sealed) => sealed,
                None => cursor.seal(position)?,
            };
            self.body
                .push_str(&format!("event: ready\nid: {sealed}\ndata: {{}}\n\n"));
            token = Some(sealed);
        }
        let observed_batch = (caught_up && complete_observation).then(|| ObservedEvents {
            epoch,
            after,
            head,
            has_global: self.observed_global,
            projects: self.observed_projects.into_iter().collect(),
        });
        Ok(EventPage {
            body: self.body,
            cursor: token.unwrap_or_else(|| resume.to_owned()),
            caught_up,
            authority,
            wake_scope: StreamWakeScope {
                epoch,
                head,
                position,
                watched_projects,
                observed_batch,
            },
        })
    }

    fn push_checkpoint(&mut self, browser: bool, sealed: &str) {
        if !browser {
            self.body
                .push_str(&format!("event: checkpoint\nid: {sealed}\ndata: {{}}\n\n"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_buffer_uses_capped_geometric_growth() {
        let mut buf = PageBuffer::default();
        let (mut allocations, mut last_cap) = (0usize, 0usize);
        let max_bytes = 64 * 1024;
        for idx in 0..200 {
            let wire = format!("event: change\nid: c{idx}\ndata: {{\"seq\":{idx}}}\n\n");
            assert_eq!(buf.push_wire(&wire, 0, max_bytes), Some(true));
            let cap = buf.body.capacity();
            allocations += usize::from(cap != last_cap);
            last_cap = cap;
        }
        assert!(
            allocations <= 12,
            "expected logarithmic reallocations, got {allocations}"
        );
        assert!(buf.body.capacity() <= max_bytes);
    }
}
