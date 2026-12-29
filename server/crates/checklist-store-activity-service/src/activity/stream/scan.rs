use super::{Cursor, Error, EventPage, PAGE_BYTES, PAGE_ROWS, Row, Window, change};
use checklist_domain::identity::Digest;
use checklist_store_activity::PageBuffer;
use serde_json::{Value, json};

#[derive(Default)]
pub(in crate::activity) struct PageScan {
    browser: bool,
    after: i64,
    pub(super) scanned: i64,
    pub(in crate::activity) position: i64,
    last_sent: i64,
    token: Option<String>,
    buf: PageBuffer,
    pub(in crate::activity) truncated: bool,
    pub(in crate::activity) complete_observation: bool,
}

impl PageScan {
    pub(in crate::activity) fn new(after: i64, browser: bool) -> Self {
        Self {
            browser,
            after,
            position: after,
            last_sent: after,
            ..Self::default()
        }
    }
    pub(in crate::activity) fn record_observed(&mut self, project: Option<&str>) {
        self.buf.record_observed(project);
    }
    pub(in crate::activity) fn browser_change(
        &mut self,
        change: super::super::browser::BrowserChange<'_>,
        cursor: &Cursor<'_>,
    ) -> Result<bool, Error> {
        self.scanned += 1;
        let first = change.projections.first().ok_or(Error::Conflict)?;
        let mut data = json!({"project_id": change.project, "projection": first});
        if change.projections.len() > 1 {
            data["projections"] = json!(change.projections);
        }
        if !change.tickets.is_empty() {
            data["tickets"] = checklist_store_activity::ticket_deltas_json(change.tickets);
        }
        if !self.push_frame(change.sequence, cursor, &data, change.reserved_bytes)? {
            self.truncated = true;
            return Ok(false);
        }
        self.position = change.sequence;
        Ok(true)
    }
    pub(super) fn push_change(
        &mut self,
        row: Row,
        cursor: &Cursor<'_>,
        reserved: usize,
    ) -> Result<bool, Error> {
        let mut data = json!({
            "event_id": row.id, "project_id": row.project_id, "entity_id": row.entity_id,
            "entity_kind": row.entity_kind, "revision": row.entity_revision,
            "kind": row.kind, "occurred_at": row.occurred_at
        });
        if let Some(address) = row.delivery {
            data["delivery"] = address;
        }
        self.push_frame(row.seq, cursor, &data, reserved)
    }
    fn push_frame(
        &mut self,
        seq: i64,
        cursor: &Cursor<'_>,
        data: &Value,
        reserved: usize,
    ) -> Result<bool, Error> {
        let sealed = cursor.seal(seq)?;
        let wire = change::change_frame(&sealed, data, self.browser)?;
        let fit = self
            .buf
            .push_wire(&wire, reserved, PAGE_BYTES)
            .ok_or(Error::CursorReset)?;
        if fit {
            (self.last_sent, self.token) = (seq, Some(sealed));
        }
        Ok(fit)
    }
    pub(super) fn finish(
        mut self,
        cursor: &Cursor<'_>,
        window: &Window,
        replaying: bool,
        resume: &str,
        (authority, watched): (Digest, Option<Vec<String>>),
    ) -> Result<EventPage, Error> {
        if self.scanned < PAGE_ROWS && !self.truncated {
            self.position = window.head;
        }
        self.buf.finish_page(
            cursor,
            (
                window.epoch,
                self.after,
                window.head,
                self.position,
                self.last_sent,
            ),
            (self.browser, replaying, self.complete_observation),
            (self.token, resume, authority, watched),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_store_activity::CursorKey;

    #[test]
    fn page_scan_uses_capped_geometric_growth_and_records_observed_batch() {
        let key = CursorKey::new(1, [7u8; 32]);
        let authority = json!({"scope": "test"});
        let scope_digest = Digest::canonical(&authority).expect("authority digest");
        let cursor = Cursor::new(&key, 1_700_000_000, "stream", &authority, &json!(1))
            .expect("create cursor");
        let mut scan = PageScan::new(10, false);
        for seq in 11..=110 {
            let proj = ["proj-a", "proj-b"][(seq % 2) as usize];
            scan.record_observed(Some(proj));
            assert!(
                scan.push_frame(seq, &cursor, &json!({"seq": seq, "kind": "edit"}), 0)
                    .unwrap()
            );
        }
        scan.complete_observation = true;
        let page = scan
            .finish(
                &cursor,
                &Window {
                    epoch: 1,
                    floor: 0,
                    head: 110,
                    now: 1_700_000_000,
                },
                false,
                "",
                (scope_digest, Some(vec!["proj-a".to_owned()])),
            )
            .expect("finish page");
        let observed = page.wake_scope.observed_batch.expect("complete batch");
        assert_eq!(
            (observed.after, observed.head, observed.has_global),
            (10, 110, false)
        );
        assert_eq!(observed.projects, vec!["proj-a", "proj-b"]);
    }
}
