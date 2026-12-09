use reqwest::Body;
use std::{
    fs::{File, Metadata},
    io::{self, Read, Seek, SeekFrom},
};
use tokio::sync::OwnedSemaphorePermit;

/// An unnamed upload file and the host capacity it occupies. Field order closes
/// the file before releasing the permit.
#[derive(Debug)]
pub struct StagedFile {
    file: File,
    permit: Option<OwnedSemaphorePermit>,
}

impl StagedFile {
    pub fn new(file: File, permit: OwnedSemaphorePermit) -> Self {
        Self {
            file,
            permit: Some(permit),
        }
    }

    pub fn metadata(&self) -> io::Result<Metadata> {
        self.file.metadata()
    }

    pub(super) fn into_body(self) -> Body {
        if self.permit.is_none() {
            return tokio::fs::File::from_std(self.file).into();
        }
        Body::wrap_stream(futures_util::stream::try_unfold(self, Self::next_chunk))
    }

    async fn next_chunk(mut self) -> io::Result<Option<(Vec<u8>, Self)>> {
        // A canceled upload can leave this read running. The job owns the only
        // descriptor and its permit until the read returns.
        tokio::task::spawn_blocking(move || {
            let mut chunk = vec![0; 64 * 1024];
            let size = self.read(&mut chunk)?;
            chunk.truncate(size);
            Ok((size != 0).then_some((chunk, self)))
        })
        .await
        .map_err(io::Error::other)?
    }
}

impl From<File> for StagedFile {
    fn from(file: File) -> Self {
        Self { file, permit: None }
    }
}

impl Read for StagedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl Seek for StagedFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}
