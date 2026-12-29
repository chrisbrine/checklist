use crate::{INITIAL_WINDOW_BYTES, Source, be32};
use futures_util::stream::{self, BoxStream};
use object_store::{
    Attributes, CopyOptions, GetOptions, GetRange, GetResult, GetResultPayload, ListResult,
    MultipartUpload, ObjectMeta, ObjectStore, PutMultipartOptions, PutOptions, PutPayload,
    PutResult, path::Path,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug)]
struct CountingStore {
    bytes: Vec<u8>,
    etag: String,
    gets: AtomicUsize,
}

impl std::fmt::Display for CountingStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CountingStore")
    }
}

impl ObjectStore for CountingStore {
    fn put_opts<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _: &'life1 Path,
        _: PutPayload,
        _: PutOptions,
    ) -> Pin<Box<dyn Future<Output = object_store::Result<PutResult>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        unimplemented!()
    }

    fn put_multipart_opts<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _: &'life1 Path,
        _: PutMultipartOptions,
    ) -> Pin<
        Box<
            dyn Future<Output = object_store::Result<Box<dyn MultipartUpload>>>
                + Send
                + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        unimplemented!()
    }

    fn get_opts<'life0, 'life1, 'async_trait>(
        &'life0 self,
        location: &'life1 Path,
        options: GetOptions,
    ) -> Pin<Box<dyn Future<Output = object_store::Result<GetResult>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.gets.fetch_add(1, Ordering::SeqCst);
            let range = match options.range {
                Some(GetRange::Bounded(r)) => r,
                _ => 0..self.bytes.len() as u64,
            };
            let slice = self.bytes[range.start as usize..range.end as usize].to_vec();
            let meta = ObjectMeta {
                location: location.clone(),
                last_modified: Default::default(),
                size: self.bytes.len() as u64,
                e_tag: Some(self.etag.clone()),
                version: None,
            };
            Ok(GetResult {
                payload: stream_payload(slice),
                meta,
                range,
                attributes: Attributes::default(),
                extensions: Default::default(),
            })
        })
    }

    fn delete_stream(
        &self,
        _: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        unimplemented!()
    }

    fn list(&self, _: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        unimplemented!()
    }

    fn list_with_delimiter<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _: Option<&'life1 Path>,
    ) -> Pin<Box<dyn Future<Output = object_store::Result<ListResult>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        unimplemented!()
    }

    fn copy_opts<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        _: &'life1 Path,
        _: &'life2 Path,
        _: CopyOptions,
    ) -> Pin<Box<dyn Future<Output = object_store::Result<()>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        unimplemented!()
    }
}

fn stream_payload(slice: Vec<u8>) -> GetResultPayload {
    GetResultPayload::Stream(Box::pin(stream::once(async move { Ok(slice.into()) })))
}

fn sample_wav() -> Vec<u8> {
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&52u32.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"JUNK");
    wav.extend_from_slice(&4u32.to_le_bytes());
    wav.extend_from_slice(&[0; 4]);
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&8000u32.to_le_bytes());
    wav.extend_from_slice(&16000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&4u32.to_le_bytes());
    wav.extend_from_slice(&[0; 4]);
    wav
}

fn block_ready<F: Future>(future: F) -> F::Output {
    let mut future = Box::pin(future);
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    match future.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(out) => out,
        std::task::Poll::Pending => {
            panic!("in-memory CountingStore future must complete immediately")
        }
    }
}

fn padded_mp4() -> Vec<u8> {
    const MP4: &[u8] = include_bytes!("../../../checklist-difftest/fixtures/3Gb/selected-avc.mp4");
    let ftyp_len = be32(MP4, 0).unwrap() as usize;
    let mut padded = Vec::from(&MP4[..ftyp_len]);
    for _ in 0..5 {
        padded.extend_from_slice(&16u32.to_be_bytes());
        padded.extend_from_slice(b"free");
        padded.extend_from_slice(&[0u8; 8]);
    }
    let shift = 5 * 16u32;
    let mut rest = MP4[ftyp_len..].to_vec();
    let stco_at = rest.windows(4).position(|b| b == b"stco").unwrap();
    let entry_count = be32(&rest, stco_at + 8).unwrap() as usize;
    for i in 0..entry_count {
        let off = stco_at + 12 + i * 4;
        let v = be32(&rest, off).unwrap() + shift;
        rest[off..off + 4].copy_from_slice(&v.to_be_bytes());
    }
    padded.extend_from_slice(&rest);
    padded
}

#[test]
fn source_wave_and_fetch_movie_coalesce_range_reads() {
    let store = CountingStore {
        bytes: sample_wav(),
        etag: "etag-wav".into(),
        gets: AtomicUsize::new(0),
    };
    let path = Path::from("clip.wav");
    let source = Source {
        bucket: &store,
        path: &path,
        etag: "etag-wav",
        size: store.bytes.len() as u64,
    };
    block_ready(async {
        let initial = source
            .read(0, source.size.min(INITIAL_WINDOW_BYTES))
            .await
            .unwrap();
        assert_eq!(store.gets.load(Ordering::SeqCst), 1);
        assert!(source.wave(&initial).await.is_some());
        assert_eq!(store.gets.load(Ordering::SeqCst), 1);
    });

    let mp4_store = CountingStore {
        bytes: padded_mp4(),
        etag: "etag-mp4".into(),
        gets: AtomicUsize::new(0),
    };
    let mp4_path = Path::from("clip.mp4");
    let mp4_source = Source {
        bucket: &mp4_store,
        path: &mp4_path,
        etag: "etag-mp4",
        size: mp4_store.bytes.len() as u64,
    };
    block_ready(async {
        let initial = mp4_source
            .read(0, mp4_source.size.min(INITIAL_WINDOW_BYTES))
            .await
            .unwrap();
        let fetched = mp4_source.fetch_movie(&initial).await.unwrap();
        assert!(fetched.validate().is_ok());
        assert!(
            mp4_store.gets.load(Ordering::SeqCst) <= 2,
            "expected <= 2 S3 range GETs, observed {}",
            mp4_store.gets.load(Ordering::SeqCst)
        );
    });
}
