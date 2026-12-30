use super::*;
use checklist_store_retention_effects::record_proofs::{COLLECT_LIMIT, collects, token_hash};

impl<'a, 'b> Strings<'a, 'b> {
    pub(super) fn new(targets: &'b HashSet<&'a str>, limit: usize) -> Self {
        Self {
            targets,
            found: HashSet::new(),
            token: Vec::new(),
            limit,
            quoted: false,
            escape: Escape::None,
            has_escape: false,
            hashes: None,
        }
    }

    /// Also keep the token hash of every decoded string of 1 to 512 bytes.
    pub(super) fn collect_hashes(&mut self) {
        self.limit = self.limit.max(COLLECT_LIMIT);
        self.hashes = Some(HashSet::new());
    }

    pub(super) fn read(&mut self, data: &[u8]) -> Result<(), Fault> {
        for &byte in data {
            self.read_byte(byte)?;
        }
        Ok(())
    }

    fn read_byte(&mut self, byte: u8) -> Result<(), Fault> {
        if !self.quoted {
            self.read_unquoted(byte);
            return Ok(());
        }
        if self.token.len() <= self.limit {
            self.token.push(byte);
        }
        // Check escapes even after the string outgrows the lookup buffer.
        self.escape = self.next_escape(byte)?;
        Ok(())
    }

    fn read_unquoted(&mut self, byte: u8) {
        if byte == b'"' {
            self.quoted = true;
            self.has_escape = false;
            self.token.clear();
            self.token.push(byte);
        }
    }

    fn next_escape(&mut self, byte: u8) -> Result<Escape, Fault> {
        Ok(match (self.escape, byte) {
            (Escape::None, b'\\') => {
                self.has_escape = true;
                Escape::AfterBackslash {
                    low_surrogate: false,
                }
            }
            (Escape::None, b'"') => {
                self.end_string()?;
                Escape::None
            }
            (Escape::None, _) => Escape::None,
            (Escape::NeedLowSurrogate, b'\\') => Escape::AfterBackslash {
                low_surrogate: true,
            },
            (Escape::AfterBackslash { low_surrogate }, b'u') => Escape::Unicode {
                value: 0,
                remaining: 4,
                low_surrogate,
            },
            (
                Escape::AfterBackslash {
                    low_surrogate: false,
                },
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't',
            ) => Escape::None,
            (
                Escape::Unicode {
                    value,
                    remaining,
                    low_surrogate,
                },
                digit,
            ) => unicode_escape(value, remaining, low_surrogate, digit)?,
            _ => return Err(unproved(())),
        })
    }

    fn end_string(&mut self) -> Result<(), Fault> {
        self.quoted = false;
        if self.token.len() > self.limit {
            return Ok(());
        }
        let decoded;
        let value = if self.has_escape {
            decoded = serde_json::from_slice::<String>(&self.token).map_err(unproved)?;
            decoded.as_str()
        } else {
            str::from_utf8(&self.token[1..self.token.len() - 1]).map_err(unproved)?
        };
        if let Some(&target) = self.targets.get(value) {
            self.found.insert(target);
        }
        if let Some(hashes) = &mut self.hashes
            && collects(value)
        {
            hashes.insert(token_hash(value));
        }
        Ok(())
    }

    pub(super) fn end_document(&self) -> Result<(), Fault> {
        if self.quoted {
            Err(unproved(()))
        } else {
            Ok(())
        }
    }
}

fn unicode_escape(
    value: u16,
    remaining: u8,
    low_surrogate: bool,
    digit: u8,
) -> Result<Escape, Fault> {
    let digit = char::from(digit).to_digit(16).ok_or_else(|| unproved(()))?;
    let value = (value << 4) | digit as u16;
    Ok(if remaining > 1 {
        Escape::Unicode {
            value,
            remaining: remaining - 1,
            low_surrogate,
        }
    } else {
        match (value, low_surrogate) {
            (0xdc00..=0xdfff, true) => Escape::None,
            (_, true) | (0xdc00..=0xdfff, false) => return Err(unproved(())),
            (0xd800..=0xdbff, false) => Escape::NeedLowSurrogate,
            (_, false) => Escape::None,
        }
    })
}
