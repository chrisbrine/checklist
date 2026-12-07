//! Streaming validation for the variable catalogs in a sealed manifest.

use crate::{
    frame::read_frame,
    inventory::{Blob, MAX_FILES, Managed},
};
use serde::de::DeserializeOwned;
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions, remove_file},
    io::{self, BufRead, BufReader, Read},
    marker::PhantomData,
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::Path,
};

pub fn read_files(
    rows: impl Iterator<Item = io::Result<Blob>>,
) -> io::Result<BTreeMap<String, Blob>> {
    let mut files = BTreeMap::new();
    for row in rows {
        let row = row?;
        row.validate().map_err(invalid)?;
        let path = &row.path;
        if path.len() > 263
            || files.len() == MAX_FILES
            || files.last_key_value().is_some_and(|(last, _)| last >= path)
        {
            return Err(invalid("invalid or unordered file descriptor"));
        }
        files.insert(path.clone(), row);
    }
    Ok(files)
}

pub enum ManagedInventory {
    Inline(Vec<Managed>),
    Sealed(Blob, Snapshot),
}

impl ManagedInventory {
    pub fn rows<'a, E, I: Iterator<Item = Result<Managed, E>>>(
        &'a self,
        open: impl FnOnce(&Blob, BufReader<SnapshotReader<'a>>) -> Result<I, E>,
    ) -> Result<impl Iterator<Item = Result<Managed, E>>, E> {
        let (inline, stream) = match self {
            Self::Inline(rows) => (Some(rows.iter().cloned().map(Ok)), None),
            Self::Sealed(file, snapshot) => (None, Some(open(file, snapshot.reader())?)),
        };
        Ok(inline
            .into_iter()
            .flatten()
            .chain(stream.into_iter().flatten()))
    }
}

/// An unlinked spool in the operator's private staging directory. Verify
/// the bytes from this descriptor before allowing any replay with side effects.
pub struct Snapshot(File);

impl Snapshot {
    pub fn copy(
        source: File,
        bundle: &Path,
        nonce: impl std::fmt::Display,
        size: u64,
    ) -> io::Result<Self> {
        let bundle = std::path::absolute(bundle)?;
        let parent = bundle
            .parent()
            .ok_or_else(|| invalid("bundle has no staging parent"))?;
        let temporary = parent.join(format!(".move-inventory-{nonce}"));
        if source.metadata()?.len() != size {
            return Err(invalid("inventory stream length"));
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        remove_file(temporary)?;
        if io::copy(&mut source.take(size + 1), &mut file)? != size {
            return Err(invalid("inventory stream length"));
        }
        Ok(Self(file))
    }

    fn reader(&self) -> BufReader<SnapshotReader<'_>> {
        BufReader::new(SnapshotReader {
            file: &self.0,
            offset: 0,
        })
    }
}

pub struct SnapshotReader<'a> {
    file: &'a File,
    offset: u64,
}

impl Read for SnapshotReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.file.read_at(buffer, self.offset)?;
        self.offset += read as u64;
        Ok(read)
    }
}

pub struct Stream<R, H, T> {
    input: R,
    hash: Option<H>,
    update: fn(&mut H, &[u8]),
    finish: fn(H) -> [u8; 32],
    raw: Vec<u8>,
    bytes: i64,
    rows: i64,
    expected: [u8; 32],
    row: PhantomData<T>,
}

impl<R: BufRead, H, T: DeserializeOwned> Stream<R, H, T> {
    pub fn new(
        input: R,
        descriptor: &Blob,
        hash: H,
        update: fn(&mut H, &[u8]),
        finish: fn(H) -> [u8; 32],
    ) -> io::Result<Self> {
        Ok(Self {
            input,
            hash: Some(hash),
            update,
            finish,
            raw: Vec::new(),
            bytes: descriptor.bytes().map_err(invalid)?,
            rows: descriptor.record_count,
            expected: descriptor.digest().map_err(invalid)?,
            row: PhantomData,
        })
    }

    fn read(&mut self) -> io::Result<Option<T>> {
        if !read_frame(&mut self.input, &mut self.raw)? {
            let hash = self.hash.take().expect("an active inventory reader");
            return (self.bytes == 0 && self.rows == 0 && (self.finish)(hash) == self.expected)
                .then_some(None)
                .ok_or_else(|| invalid("inventory stream seal"));
        }
        self.rows -= 1;
        self.bytes -= self.raw.len() as i64;
        if self.rows < 0 || self.bytes < 0 || self.raw.last() != Some(&b'\n') {
            return Err(invalid("inventory stream framing or count"));
        }
        if let Some(hash) = &mut self.hash {
            (self.update)(hash, &self.raw);
        }
        serde_json::from_slice(&self.raw)
            .map(Some)
            .map_err(io::Error::other)
    }
}

impl<R: BufRead, H, T: DeserializeOwned> Iterator for Stream<R, H, T> {
    type Item = io::Result<T>;

    fn next(&mut self) -> Option<Self::Item> {
        self.hash.as_ref()?;
        let result = self.read();
        if result.is_err() {
            self.hash = None;
        }
        result.transpose()
    }
}

pub fn matches_bytes<H>(
    input: impl Read,
    size: u64,
    expected: [u8; 32],
    mut hash: H,
    update: fn(&mut H, &[u8]),
    finish: fn(H) -> [u8; 32],
) -> io::Result<bool> {
    let mut input = input.take(size + 1);
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        update(&mut hash, &buffer[..read]);
    }
    Ok(input.limit() == 1 && finish(hash) == expected)
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
