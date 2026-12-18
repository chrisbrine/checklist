use std::io::{self, Cursor, Read};
use tokio::sync::mpsc;

pub(super) struct JsonParts {
    pub(super) incoming: mpsc::Receiver<Vec<u8>>,
    pub(super) part: Cursor<Vec<u8>>,
    pub(super) utf8_tail: Vec<u8>,
}

impl Read for JsonParts {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if into.is_empty() {
            return Ok(0);
        }
        if self.part.position() == self.part.get_ref().len() as u64 && !self.next_part()? {
            return Ok(0);
        }
        self.part.read(into)
    }
}

impl JsonParts {
    fn next_part(&mut self) -> io::Result<bool> {
        match self.incoming.blocking_recv() {
            None if self.utf8_tail.is_empty() => Ok(false),
            None => Err(io::ErrorKind::InvalidData.into()),
            Some(data) => {
                check_utf8_part(&mut self.utf8_tail, &data)?;
                self.part = Cursor::new(data);
                Ok(true)
            }
        }
    }
}

// IgnoredAny checks JSON syntax without decoding discarded strings. Validate
// the UTF-8 separately, carrying at most three trailing bytes between parts.
fn check_utf8_part(tail: &mut Vec<u8>, mut data: &[u8]) -> io::Result<()> {
    if let Some(first) = tail.first() {
        let missing = first.leading_ones() as usize - tail.len();
        let (head, rest) = data.split_at(data.len().min(missing));
        tail.extend_from_slice(head);
        if head.len() < missing {
            return Ok(());
        }
        str::from_utf8(tail).map_err(|_| io::ErrorKind::InvalidData)?;
        tail.clear();
        data = rest;
    }
    if let Err(error) = str::from_utf8(data) {
        if error.error_len().is_some() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        tail.extend_from_slice(&data[error.valid_up_to()..]);
    }
    Ok(())
}
