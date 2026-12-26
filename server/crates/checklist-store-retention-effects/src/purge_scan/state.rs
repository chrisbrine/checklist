use super::PurgeReceiptScan;
use super::sql::{Body, BodyRow, ChangedRow, PageRow, ReceiptKey};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Debug)]
pub(super) struct TicketMatches {
    pub(super) task_id: String,
    pub(super) keys: HashSet<String>,
    pub(super) matched: BTreeMap<ReceiptKey, bool>,
    pub(super) overflowed: bool,
}

impl PurgeReceiptScan {
    pub(super) fn record_page_row(&mut self, row: PageRow) {
        let key = (row.principal, row.command_id);
        if row.scope_match {
            self.insert_shared(key, row.protected);
            return;
        }
        self.insert_key_matches(&key, row.protected, &row.matched_keys);
        if let Some(payload) = row.payload_id {
            self.bodies.push_back(Body {
                principal: key.0,
                command: key.1,
                payload,
                bytes: row.bytes.unwrap_or_default(),
                protected: row.protected,
            });
        }
    }

    pub(super) fn apply_catch_up(
        &mut self,
        updates: Vec<ChangedRow>,
        body_hits: HashMap<ReceiptKey, BodyRow>,
    ) {
        for row in updates {
            let key = (row.principal.clone(), row.command_id.clone());
            self.apply_catch_up_row(key.clone(), row, body_hits.get(&key));
        }
    }

    fn apply_catch_up_row(&mut self, key: ReceiptKey, row: ChangedRow, body: Option<&BodyRow>) {
        if !row.terminal {
            self.remove_receipt(&key);
            return;
        }
        let shared = row.scope_match || body.is_some_and(|hit| hit.corrupt);
        if shared {
            self.insert_shared(key.clone(), row.protected);
        } else if !self.shared_overflowed {
            self.shared_matches.remove(&key);
        }
        let owners = self.matched_owners(&row.matched_keys, body);
        self.sync_ticket_receipt(&key, row.protected, &owners);
    }

    fn remove_receipt(&mut self, key: &ReceiptKey) {
        if !self.shared_overflowed {
            self.shared_matches.remove(key);
        }
        for ticket in self.tickets.iter_mut().filter(|t| !t.overflowed) {
            ticket.matched.remove(key);
        }
    }

    fn matched_owners(&self, inline_keys: &[String], body: Option<&BodyRow>) -> HashSet<usize> {
        let body_keys = body.into_iter().flat_map(|hit| hit.matched_keys.iter());
        inline_keys
            .iter()
            .chain(body_keys)
            .filter_map(|key| self.key_owners.get(key))
            .flatten()
            .copied()
            .collect()
    }

    fn sync_ticket_receipt(&mut self, key: &ReceiptKey, protected: bool, owners: &HashSet<usize>) {
        let limit = self.limit as usize;
        for (idx, ticket) in self.tickets.iter_mut().enumerate() {
            sync_one_ticket(
                ticket,
                &self.shared_matches,
                (key, protected),
                owners.contains(&idx),
                limit,
            );
        }
    }

    pub(super) fn insert_shared(&mut self, key: ReceiptKey, protected: bool) {
        let limit = self.limit as usize;
        if self.shared_overflowed {
            return;
        }
        self.shared_matches.insert(key, protected);
        if self.shared_matches.len() > limit {
            self.shared_overflowed = true;
            return;
        }
        for ticket in self.tickets.iter_mut().filter(|t| !t.overflowed) {
            update_overflow(ticket, &self.shared_matches, limit);
        }
    }

    pub(super) fn insert_key_matches(
        &mut self,
        key: &ReceiptKey,
        protected: bool,
        matched_keys: &[String],
    ) {
        let owners: HashSet<usize> = matched_keys
            .iter()
            .filter_map(|matched| self.key_owners.get(matched))
            .flatten()
            .copied()
            .collect();
        for idx in owners {
            self.insert_ticket_match(idx, key, protected);
        }
    }

    fn insert_ticket_match(&mut self, idx: usize, key: &ReceiptKey, protected: bool) {
        if self.tickets[idx].overflowed {
            return;
        }
        let limit = self.limit as usize;
        self.tickets[idx].matched.insert(key.clone(), protected);
        update_overflow(&mut self.tickets[idx], &self.shared_matches, limit);
    }
}

fn sync_one_ticket(
    ticket: &mut TicketMatches,
    shared: &BTreeMap<ReceiptKey, bool>,
    (key, protected): (&ReceiptKey, bool),
    is_owner: bool,
    limit: usize,
) {
    if ticket.overflowed {
        return;
    }
    if is_owner {
        ticket.matched.insert(key.clone(), protected);
        update_overflow(ticket, shared, limit);
    } else {
        ticket.matched.remove(key);
    }
}

fn update_overflow(ticket: &mut TicketMatches, shared: &BTreeMap<ReceiptKey, bool>, limit: usize) {
    if ticket.matched.len() > limit {
        ticket.overflowed = true;
        return;
    }
    if ticket.matched.len() + shared.len() <= limit {
        return;
    }
    let extra = ticket
        .matched
        .keys()
        .filter(|key| !shared.contains_key(*key))
        .count();
    if shared.len() + extra > limit {
        ticket.overflowed = true;
    }
}
