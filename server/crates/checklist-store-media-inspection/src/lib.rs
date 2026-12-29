//! Byte-only probes for PCM, bounded images and self-contained ISO movies.
//! No format can open a path, network connection, or nested decoder.

use object_store::{GetOptions, ObjectStore, path::Path};

pub mod attachment_media;
mod image;
mod movie;
pub mod s3_key;

pub use image::{
    IconError, PreparedProjectIcon, image, normalize_project_icon, project_icon_decoded_bytes,
};
pub use movie::FetchedMovie;

pub(crate) const INITIAL_WINDOW_BYTES: u64 = 8 * 1024;
const HEADER_LIMIT: u64 = 256;
const IMAGE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum MovieIssue {
    Malformed,
    UnsupportedCodec,
}

pub struct Source<'a> {
    pub bucket: &'a dyn ObjectStore,
    pub path: &'a Path,
    pub etag: &'a str,
    pub size: u64,
}

pub(crate) struct Window<'a> {
    source: &'a Source<'a>,
    origin: u64,
    bytes: Vec<u8>,
}

impl<'a> Window<'a> {
    pub(crate) fn new(source: &'a Source<'a>, initial: &[u8]) -> Self {
        Self {
            source,
            origin: 0,
            bytes: initial.to_vec(),
        }
    }

    pub(crate) async fn read(&mut self, offset: u64, count: u64) -> Option<Vec<u8>> {
        let end = offset.checked_add(count)?;
        if count == 0 || end > self.source.size {
            return None;
        }
        let window_end = self.origin.checked_add(self.bytes.len() as u64)?;
        if offset >= self.origin && end <= window_end {
            let start = (offset - self.origin) as usize;
            return Some(self.bytes[start..start + count as usize].to_vec());
        }
        if count <= INITIAL_WINDOW_BYTES {
            let fetch = (self.source.size - offset).min(INITIAL_WINDOW_BYTES);
            self.bytes = self.source.read(offset, fetch).await?;
            self.origin = offset;
            return Some(self.bytes[..count as usize].to_vec());
        }
        self.source.read(offset, count).await
    }
}

impl Source<'_> {
    pub async fn read_all(&self) -> Option<Vec<u8>> {
        if self.size == 0 {
            Some(Vec::new())
        } else {
            self.read(0, self.size).await
        }
    }

    pub async fn read_initial(&self) -> Option<Vec<u8>> {
        self.read(0, self.size.min(INITIAL_WINDOW_BYTES)).await
    }

    pub async fn read_or_reuse(&self, head: Vec<u8>) -> Option<Vec<u8>> {
        if head.len() as u64 == self.size {
            Some(head)
        } else {
            self.read(0, self.size).await
        }
    }

    pub async fn read(&self, offset: u64, count: u64) -> Option<Vec<u8>> {
        let end = offset.checked_add(count)?;
        if count == 0 || count > IMAGE_BYTES || end > self.size {
            return None;
        }
        let object = self
            .bucket
            .get_opts(
                self.path,
                GetOptions {
                    if_match: Some(self.etag.into()),
                    range: Some((offset..end).into()),
                    ..GetOptions::default()
                },
            )
            .await
            .ok()?;
        if object.meta.size != self.size
            || object.meta.e_tag.as_deref() != Some(self.etag)
            || object.range != (offset..end)
        {
            return None;
        }
        let mut stream = object.into_stream();
        let mut output = Vec::with_capacity(count as usize);
        use futures_util::TryStreamExt;
        while let Some(part) = stream.try_next().await.ok()? {
            if output.len().checked_add(part.len())? > count as usize {
                return None;
            }
            output.extend_from_slice(&part);
        }
        (output.len() == count as usize).then_some(output)
    }

    pub async fn wave(&self, beginning: &[u8]) -> Option<()> {
        if beginning.get(0..4)? != b"RIFF"
            || beginning.get(8..12)? != b"WAVE"
            || u64::from(u32::from_le_bytes(read(beginning, 4)?)).checked_add(8)? != self.size
        {
            return None;
        }
        let mut window = Window::new(self, beginning);
        let mut offset = 12;
        let mut format = None;
        let mut payload = None;
        for _ in 0..HEADER_LIMIT {
            if offset == self.size {
                let (alignment, rate) = format?;
                let bytes = payload?;
                return (bytes > 0 && bytes % alignment == 0 && bytes <= rate * 1800).then_some(());
            }
            let header = window.read(offset, 8).await?;
            let bytes = u64::from(u32::from_le_bytes(read(&header, 4)?));
            let start = offset.checked_add(8)?;
            offset = start.checked_add(bytes)?.checked_add(bytes % 2)?;
            if offset > self.size {
                return None;
            }
            match &header[..4] {
                b"fmt " if format.is_none() && bytes >= 16 => {
                    format = Some(wave_format(&window.read(start, 16).await?)?);
                }
                b"data" if payload.is_none() => payload = Some(bytes),
                b"fmt " | b"data" => return None,
                _ => (),
            }
        }
        None
    }
}

fn read<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn wave_format(bytes: &[u8]) -> Option<(u64, u64)> {
    let word = |at| read(bytes, at).map(u16::from_le_bytes).map(u64::from);
    let dword = |at| read(bytes, at).map(u32::from_le_bytes).map(u64::from);
    let channels = word(2)?;
    let rate = dword(4)?;
    let width = word(14)?;
    let alignment = word(12)?;
    let bytes_per_second = dword(8)?;
    (word(0)? == 1
        && (1..=2).contains(&channels)
        && (1..=192_000).contains(&rate)
        && matches!(width, 8 | 16 | 24 | 32)
        && alignment == channels * width / 8
        && bytes_per_second == rate * alignment)
        .then_some((alignment, bytes_per_second))
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    read(bytes, at).map(u32::from_be_bytes)
}

#[cfg(test)]
mod tests;
