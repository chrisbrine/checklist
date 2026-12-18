//! SQL text of each counted statement, so a budget report names every statement (CL-739).

use std::collections::HashMap;

/// One connection's prepared statement texts and the statement its open portal runs.
#[derive(Default)]
pub(super) struct ConnStatements {
    prepared: HashMap<String, String>,
    bound: String,
}

impl ConnStatements {
    /// Track Parse and Bind frames, and return the SQL text that a simple Query or an
    /// Execute frame runs: exactly the frames that `WireCounts` counts as statements.
    pub(super) fn observe(&mut self, tag: u8, body: &[u8]) -> Option<String> {
        let mut fields = body.split(|byte| *byte == 0).map(String::from_utf8_lossy);
        match tag {
            b'P' => {
                let name = fields.next().unwrap_or_default().into_owned();
                let sql = fields.next().unwrap_or_default();
                self.prepared.insert(name, one_line(&sql));
                None
            }
            b'B' => {
                let statement = fields.nth(1).unwrap_or_default();
                let sql = self.prepared.get(statement.as_ref());
                self.bound = sql.cloned().unwrap_or_default();
                None
            }
            b'Q' => Some(one_line(&fields.next().unwrap_or_default())),
            b'E' => Some(self.bound.clone()),
            _ => None,
        }
    }
}

/// The statement on one line, cut to a readable prefix.
fn one_line(sql: &str) -> String {
    let line = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(160).collect()
}
