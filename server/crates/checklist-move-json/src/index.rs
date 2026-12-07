//! A bounded reader can revisit a sealed row by its offset without retaining its body.

use crate::frame::read_frame;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    collections::HashMap,
    fmt::Display,
    io::{self, BufRead},
};

type Key = (bool, String, String);

#[derive(Default)]
pub struct FrameIndex<P>(HashMap<Key, (P, u64)>);

impl<P: Copy> FrameIndex<P> {
    pub fn add(
        &mut self,
        location: P,
        table: &str,
        family: &str,
        mut file: impl BufRead,
    ) -> io::Result<()> {
        let mut offset = 0;
        let mut bytes = Vec::new();
        while read_frame(&mut file, &mut bytes)? {
            let key = serde_json::from_slice::<IndexLine<'_>>(&bytes)
                .ok()
                .and_then(|line| line.key(table, family));
            self.0.extend(key.map(|key| (key, (location, offset))));
            offset += bytes.len() as u64;
        }
        Ok(())
    }

    /// Commands use a principal and ID. Other families use the stream label and row ID.
    pub fn location(&self, command: bool, scope: &str, id: &str) -> Option<(P, u64)> {
        self.0.get(&(command, scope.into(), id.into())).copied()
    }
}

#[derive(Deserialize)]
struct IndexLine<'a> {
    key: Vec<String>,
    #[serde(borrow)]
    body: &'a RawValue,
}

#[derive(Deserialize)]
struct Exit {
    data: ExitData,
}

#[derive(Deserialize)]
struct ExitData {
    membership_id: String,
}

impl IndexLine<'_> {
    fn key(&self, table: &str, family: &str) -> Option<Key> {
        let first = self.key.first()?;
        if table == "commands" {
            return Some((true, first.clone(), self.key.get(1)?.clone()));
        }
        let key = if family == "triage_membership_exit" {
            serde_json::from_str::<Exit>(self.body.get())
                .ok()?
                .data
                .membership_id
        } else {
            first.clone()
        };
        Some((false, family.into(), key))
    }
}

#[derive(Default, Serialize)]
pub struct Refusals {
    total: u64,
    entries: Vec<Refusal>,
}

#[derive(Serialize)]
struct Refusal {
    stream: String,
    ordinal: u64,
    reason: String,
}

impl Refusals {
    pub fn record(&mut self, stream: &str, ordinal: u64, reason: Option<impl Display>) {
        let Some(reason) = reason else { return };
        self.total += 1;
        if self.entries.len() < crate::limits::get("source_refusal_entries") {
            self.entries.push(Refusal {
                stream: stream.into(),
                ordinal,
                reason: reason.to_string(),
            });
        }
    }
}
