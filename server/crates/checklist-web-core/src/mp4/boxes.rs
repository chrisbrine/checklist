use super::{Error, Result};

/// Local cursors cannot consume a byte past the enclosing box.
pub(super) struct Reader<'a>(pub(super) &'a [u8]);

impl<'a> Reader<'a> {
    pub(super) fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let (prefix, rest) = self.0.split_at_checked(len).ok_or(Error::Truncated)?;
        self.0 = rest;
        Ok(prefix)
    }

    pub(super) fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (bytes, rest) = self.0.split_first_chunk().ok_or(Error::Truncated)?;
        self.0 = rest;
        Ok(*bytes)
    }

    pub(super) fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    pub(super) fn short(&mut self) -> Result<u16> {
        self.array().map(u16::from_be_bytes)
    }

    pub(super) fn word(&mut self) -> Result<u32> {
        self.array().map(u32::from_be_bytes)
    }

    pub(super) fn long(&mut self) -> Result<u64> {
        self.array().map(u64::from_be_bytes)
    }

    pub(super) fn version(&mut self, max: u8) -> Result<u8> {
        let [version, a, b, c] = self.array()?;
        if version > max || [a, b, c] != [0; 3] {
            return Err(Error::UnsupportedVersion);
        }
        Ok(version)
    }

    pub(super) fn count(&mut self) -> Result<usize> {
        let count = self.word()? as usize;
        if count > super::MAX_SAMPLES {
            return Err(Error::SampleLimit);
        }
        Ok(count)
    }

    pub(super) fn finish(self) -> Result<()> {
        self.0.is_empty().then_some(()).ok_or(Error::InvalidTable)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Atom<'a> {
    pub(super) kind: [u8; 4],
    pub(super) data: &'a [u8],
    pub(super) start: usize,
    depth: u8,
}

impl<'a> Atom<'a> {
    pub(super) fn root(data: &'a [u8]) -> Self {
        Self {
            kind: *b"root",
            data,
            start: 0,
            depth: 0,
        }
    }

    // No recursive descent through unknown boxes. The longest allowed path
    // is moov/trak/mdia/minf/stbl/stsd/avc1/avcC.
    pub(super) fn children(self, skip: usize) -> Result<Boxes<'a>> {
        if self.depth >= 8 {
            return Err(Error::BoxLimit);
        }
        let mut reader = Reader(self.data);
        reader.take(skip)?;
        let mut boxes = Vec::new();
        while !reader.0.is_empty() && boxes.len() < 4096 {
            let (kind, len) = header(&mut reader)?;
            let start = self.start + (self.data.len() - reader.0.len());
            let data = reader.take(len)?;
            boxes.push(Self {
                kind,
                data,
                start,
                depth: self.depth + 1,
            });
        }
        if !reader.0.is_empty() {
            return Err(Error::BoxLimit);
        }
        Ok(Boxes(boxes))
    }
}

pub(super) struct Boxes<'a>(Vec<Atom<'a>>);

impl<'a> Boxes<'a> {
    pub(super) fn all(&self, kind: [u8; 4]) -> impl Iterator<Item = Atom<'a>> + '_ {
        self.0.iter().copied().filter(move |atom| atom.kind == kind)
    }

    pub(super) fn optional(&self, kind: &[u8; 4]) -> Result<Option<Atom<'a>>> {
        let mut found = self.all(*kind);
        let first = found.next();
        if found.next().is_some() {
            return Err(Error::DuplicateBox);
        }
        Ok(first)
    }

    pub(super) fn one(&self, kind: &[u8; 4]) -> Result<Atom<'a>> {
        self.optional(kind)?.ok_or(Error::MissingBox)
    }

    pub(super) fn either(&self, a: &[u8; 4], b: &[u8; 4]) -> Result<Atom<'a>> {
        match (self.optional(a)?, self.optional(b)?) {
            (Some(value), None) | (None, Some(value)) => Ok(value),
            (None, None) => Err(Error::MissingBox),
            _ => Err(Error::DuplicateBox),
        }
    }

    pub(super) fn single(&self) -> Result<Atom<'a>> {
        match self.0.as_slice() {
            [atom] => Ok(*atom),
            _ => Err(Error::InvalidTable),
        }
    }
}

fn header(reader: &mut Reader) -> Result<([u8; 4], usize)> {
    let size = reader.word()?;
    let kind = reader.array()?;
    let (len, header) = match size {
        0 => return Err(Error::InvalidBox),
        1 => (
            usize::try_from(reader.long()?).map_err(|_| Error::Overflow)?,
            16,
        ),
        other => (other as usize, 8),
    };
    Ok((kind, len.checked_sub(header).ok_or(Error::InvalidBox)?))
}
