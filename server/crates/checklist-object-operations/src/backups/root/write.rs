use super::crypto::{IO_BUFFER_BYTES, encrypt_bytes, encrypt_stream, verify_age_file};
use super::{BackupKey, BackupRoot, Error, FileProof, Res, StdFile, disk::*, unproved};
use crate::backend::Locator;
use std::{ffi::CStr, io::BufReader, path::Path, sync::Arc};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::{runtime::Handle, sync::mpsc};

pub(super) const INLINE_OBJECT_LIMIT: u64 = 256 * 1024;
pub(super) type StageSpec = (Arc<Vec<StdFile>>, BackupKey, FileProof, Option<Publication>);
#[derive(Clone)]
pub(super) struct Publication {
    pub(super) _effect: Arc<dyn Send + Sync>,
    pub(super) runtime: Handle,
}
impl BackupRoot {
    pub(in crate::backups) async fn write(
        &self,
        l: &Locator,
        r: impl AsyncRead + Unpin,
        e: FileProof,
    ) -> Res<()> {
        let (key, root) = (BackupKey::new(l)?, self.clone());
        let (parents, key) = disk(move || {
            Ok((
                Arc::new(root.parents(&key, true)?.ok_or(Error::Unproved)?),
                key,
            ))
        })
        .await?;
        let pending = self
            .stage_reader((parents.clone(), key, e, None), r)
            .await?;
        let root = self.directory.clone();
        disk(move || publish_single(&root, &parents, pending)).await
    }
    pub(in crate::backups) async fn publish_spool(
        &self,
        l: &Locator,
        s: &Path,
        e: FileProof,
    ) -> Res<()> {
        let (key, spool, root) = (BackupKey::new(l)?, s.to_path_buf(), self.clone());
        disk(move || publish_spool_sync(&root, key, &spool, e)).await
    }
    pub(super) async fn stage_reader(
        &self,
        s: StageSpec,
        r: impl AsyncRead + Unpin,
    ) -> Res<PendingFile> {
        if s.2.bytes <= INLINE_OBJECT_LIMIT {
            stage_inline(self.clone(), s, r).await
        } else {
            stage_stream(self.clone(), s, r).await
        }
    }
    pub(in crate::backups) async fn clone_file(
        &self,
        src: &Locator,
        dst: &Locator,
        exp: FileProof,
    ) -> Res<Option<bool>> {
        let (src_key, dst_key, root) = (BackupKey::new(src)?, BackupKey::new(dst)?, self.clone());
        disk(move || clone_file_sync(&root, src_key, dst_key, exp)).await
    }
}
fn clone_file_sync(
    root: &BackupRoot,
    src_key: BackupKey,
    dst_key: BackupKey,
    exp: FileProof,
) -> Res<Option<bool>> {
    let Some(src_parents) = root.parents(&src_key, false)? else {
        return Ok(None);
    };
    let Some(src_file) = file_at(last_parent(&src_parents), &src_key.name)? else {
        return Ok(None);
    };
    let parents = Arc::new(root.parents(&dst_key, true)?.ok_or(Error::Unproved)?);
    let mut reflinked = false;
    let pending = write_pending(root, (parents.clone(), dst_key, exp, None), |d| {
        reflinked = clone_or_copy_file(&src_file, &d)?;
        Ok(())
    })?;
    publish_single(&root.directory, &parents, pending)?;
    Ok(Some(reflinked))
}
fn publish_spool_sync(root: &BackupRoot, key: BackupKey, spool: &Path, exp: FileProof) -> Res<()> {
    let parents = Arc::new(root.parents(&key, true)?.ok_or(Error::Unproved)?);
    let pending = write_pending(root, (parents.clone(), key, exp, None), |d| {
        copy_spool(spool, d)
    })?;
    publish_single(&root.directory, &parents, pending)
}
fn copy_spool(spool: &Path, mut dest: StdFile) -> Res<()> {
    let src = open_read(spool)?;
    if !src.metadata().map_err(unproved)?.is_file() {
        return Err(Error::Unproved);
    }
    let mut r = BufReader::with_capacity(IO_BUFFER_BYTES, &src);
    std::io::copy(&mut r, &mut dest).map_err(unproved)?;
    evict_page_cache(&src);
    Ok(())
}
async fn stage_inline(
    root: BackupRoot,
    spec: StageSpec,
    r: impl AsyncRead + Unpin,
) -> Res<PendingFile> {
    let exp = spec.2;
    let mut data = Vec::with_capacity(exp.bytes as usize);
    r.take(exp.bytes + 1)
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
    r: impl AsyncRead + Unpin,
) -> Res<PendingFile> {
    let (bytes, (tx, rx)) = (spec.2.bytes, mpsc::channel::<Vec<u8>>(2));
    let w = tokio::task::spawn_blocking(move || {
        write_pending(&root, spec, |f| {
            encrypt_stream(root.recipient.as_ref(), &f, rx, bytes)
        })
    });
    let pump = pump_reader(r, tx, bytes).await;
    let pending = w.await.map_err(unproved)??;
    pump?;
    Ok(pending)
}
fn publish_single(root: &StdFile, parents: &[StdFile], mut pending: PendingFile) -> Res<()> {
    let staged = pending.staged.take().ok_or(Error::Unproved)?;
    sync(&staged)?;
    evict_page_cache(&staged);
    drop(staged);
    pending.publish()?;
    sync_parents(root, parents)
}
fn write_pending(
    root: &BackupRoot,
    (p, key, exp, ctx): StageSpec,
    wr: impl FnOnce(StdFile) -> Res<()>,
) -> Res<PendingFile> {
    let (mut pending, file) = PendingFile::create(p.clone(), key, ctx)?;
    wr(file)?;
    let staged = file_at(last_parent(&p), &pending.key.pending)?.ok_or(Error::Unproved)?;
    verify_age_file(&root.identity, &staged, exp)?;
    pending.staged = Some(staged);
    Ok(pending)
}
async fn pump_reader(
    mut r: impl AsyncRead + Unpin,
    tx: mpsc::Sender<Vec<u8>>,
    mut rem: u64,
) -> Res<()> {
    while rem > 0 {
        let mut chunk = vec![0u8; rem.min(IO_BUFFER_BYTES as u64) as usize];
        let count = r.read(&mut chunk).await.map_err(unproved)?;
        if count == 0 {
            return Err(Error::Unproved);
        }
        chunk.truncate(count);
        rem -= count as u64;
        tx.send(chunk).await.map_err(unproved)?;
    }
    if r.read(&mut [0]).await.map_err(unproved)? != 0 {
        return Err(Error::Unproved);
    }
    tx.send(Vec::new()).await.map_err(unproved)
}
pub(super) struct PendingFile {
    key: BackupKey,
    parents: Arc<Vec<StdFile>>,
    pub(super) staged: Option<StdFile>,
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
        if file_at(p, &key.name)?.is_some() {
            return Err(Error::Changed);
        }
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
    pub(super) fn parents(&self) -> &Arc<Vec<StdFile>> {
        &self.parents
    }
    pub(super) fn publish(&mut self) -> Res<()> {
        let parent = last_parent(&self.parents);
        if file_at(parent, &self.key.name)?.is_some() {
            return Err(Error::Changed);
        }
        rename_file(parent, &self.key.pending, &self.key.name)?;
        self.armed = false;
        Ok(())
    }
}
impl Drop for PendingFile {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.staged.take();
        let Some(ctx) = self.pub_ctx.take() else {
            return discard_pending(last_parent(&self.parents), &self.key.pending);
        };
        let (parents, name) = (self.parents.clone(), std::mem::take(&mut self.key.pending));
        let rt = ctx.runtime.clone();
        drop(rt.spawn_blocking(move || {
            let _hold = ctx;
            discard_pending(last_parent(&parents), &name);
        }));
    }
}
fn discard_pending(parent: &StdFile, name: &CStr) {
    if remove_file(parent, name).is_ok() {
        let _ = sync(parent);
    }
}
