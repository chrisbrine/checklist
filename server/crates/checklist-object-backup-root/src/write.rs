use super::crypto::{
    IO_BUFFER_BYTES, copy_stream_buffered, encrypt_bytes, encrypt_stream, verify_age_file,
    verify_age_header,
};
use super::{BackupKey, BackupRoot, Error, FileProof, Res, StdFile, disk::*, unproved};
use std::ffi::CStr;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

pub(crate) const INLINE_OBJECT_LIMIT: u64 = 256 * 1024;
const PUMP_RING_BUFFERS: usize = 3;

pub(crate) type StageSpec = (Arc<Vec<StdFile>>, BackupKey, FileProof, Option<Publication>);

#[derive(Clone)]
pub(crate) struct Publication {
    pub(crate) _effect: Arc<dyn Send + Sync>,
    pub(crate) runtime: Handle,
}

impl BackupRoot {
    pub async fn write(
        &self,
        key: &str,
        reader: impl AsyncRead + Unpin,
        expected: FileProof,
    ) -> Res<()> {
        let (key, root) = (BackupKey::new(key)?, self.clone());
        let (parents, key) = disk(move || {
            Ok((
                Arc::new(root.parents(&key, true)?.ok_or(Error::Unproved)?),
                key,
            ))
        })
        .await?;
        let pending = self
            .stage_reader((parents.clone(), key, expected, None), reader)
            .await?;
        let root = self.directory.clone();
        disk(move || publish_single(&root, &parents, pending)).await
    }

    pub async fn publish_spool(&self, key: &str, spool: &Path, expected: FileProof) -> Res<()> {
        let (key, spool, root) = (BackupKey::new(key)?, spool.to_path_buf(), self.clone());
        disk(move || publish_spool_sync(&root, key, &spool, expected)).await
    }

    pub(crate) async fn stage_reader(
        &self,
        spec: StageSpec,
        reader: impl AsyncRead + Unpin,
    ) -> Res<PendingFile> {
        let root = self.clone();
        if spec.2.bytes <= INLINE_OBJECT_LIMIT {
            stage_inline(root, spec, reader).await
        } else {
            stage_stream(root, spec, reader).await
        }
    }
}

pub(crate) fn stage_clone_sync(
    root: &BackupRoot,
    src_key: &BackupKey,
    dst_key: BackupKey,
    exp: FileProof,
    ctx: Publication,
) -> Res<Option<(PendingFile, bool)>> {
    let Some(sp) = root.parents(src_key, false)? else {
        return Ok(None);
    };
    let Some(sf) = file_at(last_parent(&sp), &src_key.name)? else {
        return Ok(None);
    };
    let src_len = sf.metadata().map_err(unproved)?.len();
    let p = Arc::new(root.parents(&dst_key, true)?.ok_or(Error::Unproved)?);
    let (pending, file) = PendingFile::create(p.clone(), dst_key, Some(ctx))?;
    let res = clone_and_verify(root, (&sf, src_len), (&p, &pending.key.pending, file), exp);
    finish_pending(pending, res).map(Some)
}

fn clone_and_verify(
    root: &BackupRoot,
    (sf, src_len): (&StdFile, u64),
    (parents, pending_name, file): (&[StdFile], &CStr, StdFile),
    exp: FileProof,
) -> Res<(StdFile, bool)> {
    let reflinked = clone_or_copy_file(sf, &file)?;
    drop(file);
    let staged = file_at(last_parent(parents), pending_name)?.ok_or(Error::Unproved)?;
    if reflinked {
        if staged.metadata().map_err(unproved)?.len() != src_len {
            return Err(Error::Unproved);
        }
        verify_age_header(&root.identity, &staged, exp.bytes)?;
    } else {
        verify_age_file(&root.identity, &staged, exp)?;
    }
    Ok((staged, reflinked))
}

fn finish_pending<T>(mut pending: PendingFile, res: Res<(StdFile, T)>) -> Res<(PendingFile, T)> {
    match res {
        Ok((staged, extra)) => {
            pending.staged = Some(staged);
            Ok((pending, extra))
        }
        Err(err) => {
            pending.discard_sync();
            Err(err)
        }
    }
}

async fn stage_inline(
    root: BackupRoot,
    spec: StageSpec,
    reader: impl AsyncRead + Unpin,
) -> Res<PendingFile> {
    let exp = spec.2;
    let mut data = Vec::with_capacity(exp.bytes as usize);
    reader
        .take(exp.bytes + 1)
        .read_to_end(&mut data)
        .await
        .map_err(unproved)?;
    if data.len() as u64 != exp.bytes || FileProof::of(&data) != exp {
        return Err(Error::Unproved);
    }
    disk(move || {
        write_pending(&root, spec, |f| {
            encrypt_bytes(root.recipient.as_ref(), &f, &data)
        })
    })
    .await
}

async fn stage_stream(
    root: BackupRoot,
    spec: StageSpec,
    reader: impl AsyncRead + Unpin,
) -> Res<PendingFile> {
    let bytes = spec.2.bytes;
    let (data_tx, data_rx) = mpsc::channel(PUMP_RING_BUFFERS);
    let (recycle_tx, recycle_rx) = mpsc::channel(PUMP_RING_BUFFERS);
    for _ in 0..PUMP_RING_BUFFERS {
        let _ = recycle_tx.try_send(vec![0u8; IO_BUFFER_BYTES]);
    }
    let writer = tokio::task::spawn_blocking(move || {
        write_pending(&root, spec, |f| {
            encrypt_stream(root.recipient.as_ref(), &f, data_rx, recycle_tx, bytes)
        })
    });
    let pump = pump_reader(reader, data_tx, recycle_rx, bytes).await;
    let pending = writer.await.map_err(unproved)??;
    pump?;
    Ok(pending)
}

fn publish_single(root: &StdFile, parents: &[StdFile], mut pending: PendingFile) -> Res<()> {
    let res = pending.staged.take().ok_or(Error::Unproved).and_then(|s| {
        sync(&s)?;
        evict_page_cache(&s);
        drop(s);
        pending.publish()?;
        sync_parents(root, parents)
    });
    if res.is_err() {
        pending.discard_sync();
    }
    res
}

fn write_pending(
    root: &BackupRoot,
    (p, key, exp, ctx): StageSpec,
    wr: impl FnOnce(StdFile) -> Res<()>,
) -> Res<PendingFile> {
    let (pending, file) = PendingFile::create(p.clone(), key, ctx)?;
    let res = wr(file).and_then(|()| {
        let staged = file_at(last_parent(&p), &pending.key.pending)?.ok_or(Error::Unproved)?;
        verify_age_file(&root.identity, &staged, exp)?;
        Ok((staged, ()))
    });
    finish_pending(pending, res).map(|(p, ())| p)
}

pub(crate) async fn pump_reader(
    mut reader: impl AsyncRead + Unpin,
    tx: mpsc::Sender<(Vec<u8>, usize)>,
    mut recycle: mpsc::Receiver<Vec<u8>>,
    mut rem: u64,
) -> Res<()> {
    while rem > 0 {
        let mut chunk = recycle.recv().await.ok_or(Error::Unproved)?;
        let cap = rem.min(chunk.len() as u64) as usize;
        let count = reader.read(&mut chunk[..cap]).await.map_err(unproved)?;
        if count == 0 {
            return Err(Error::Unproved);
        }
        rem -= count as u64;
        tx.send((chunk, count)).await.map_err(unproved)?;
    }
    if reader.read(&mut [0]).await.map_err(unproved)? != 0 {
        return Err(Error::Unproved);
    }
    tx.send((Vec::new(), 0)).await.map_err(unproved)
}

pub(crate) struct PendingFile {
    key: BackupKey,
    parents: Arc<Vec<StdFile>>,
    pub(crate) staged: Option<StdFile>,
    armed: bool,
    pub_ctx: Option<Publication>,
}

impl PendingFile {
    fn create(
        parents: Arc<Vec<StdFile>>,
        key: BackupKey,
        pub_ctx: Option<Publication>,
    ) -> Res<(Self, StdFile)> {
        let p = last_parent(&parents);
        file_at(p, &key.name)?
            .is_none()
            .then_some(())
            .ok_or(Error::Changed)?;
        remove_file(p, &key.pending)?;
        let file = new_file_at(p, &key.pending)?;
        Ok((
            Self {
                key,
                parents,
                staged: None,
                armed: true,
                pub_ctx,
            },
            file,
        ))
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn parents(&self) -> &Arc<Vec<StdFile>> {
        &self.parents
    }

    pub(crate) fn publish(&mut self) -> Res<()> {
        let parent = last_parent(&self.parents);
        file_at(parent, &self.key.name)?
            .is_none()
            .then_some(())
            .ok_or(Error::Changed)?;
        rename_file(parent, &self.key.pending, &self.key.name)?;
        self.armed = false;
        Ok(())
    }

    fn disarm(&mut self) -> bool {
        let was = std::mem::replace(&mut self.armed, false);
        self.staged.take();
        was
    }

    fn discard_sync(&mut self) {
        if self.disarm() {
            discard_pending(last_parent(&self.parents), &self.key.pending);
        }
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if !self.disarm() {
            return;
        }
        let ctx = self.pub_ctx.take();
        let rt = ctx
            .as_ref()
            .map(|c| c.runtime.clone())
            .or_else(|| Handle::try_current().ok());
        let Some(rt) = rt else {
            return discard_pending(last_parent(&self.parents), &self.key.pending);
        };
        let (parents, name) = (self.parents.clone(), std::mem::take(&mut self.key.pending));
        drop(rt.spawn_blocking(move || {
            let _hold = ctx;
            discard_pending(last_parent(&parents), &name);
        }));
    }
}

fn publish_spool_sync(root: &BackupRoot, key: BackupKey, spool: &Path, e: FileProof) -> Res<()> {
    let parents = Arc::new(root.parents(&key, true)?.ok_or(Error::Unproved)?);
    let pending = write_pending(root, (parents.clone(), key, e, None), |d| {
        copy_spool_file(spool, d)
    })?;
    publish_single(&root.directory, &parents, pending)
}

fn copy_spool_file(spool: &Path, mut dst: StdFile) -> Res<()> {
    let mut src = open_read(spool)?;
    if !src.metadata().map_err(unproved)?.is_file() {
        return Err(Error::Unproved);
    }
    copy_stream_buffered(&mut src, &mut dst, IO_BUFFER_BYTES).map_err(unproved)?;
    evict_page_cache(&src);
    Ok(())
}

fn discard_pending(parent: &StdFile, name: &CStr) {
    if remove_file(parent, name).is_ok() {
        let _ = sync(parent);
    }
}
