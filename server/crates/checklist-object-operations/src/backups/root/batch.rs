use super::crypto::verify_age_file;
use super::write::{INLINE_OBJECT_LIMIT, PendingFile, Publication};
use super::{
    BackupKey, BackupRoot, Error, FileProof, Res, StdFile, StoredObject, disk::*, unproved,
};
use crate::backups::ExactStorage;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use std::sync::Arc;
use tokio::{runtime::Handle, sync::Semaphore};

const MANAGED_COPY_CONCURRENCY: usize = 8;
const MANAGED_COPY_BYTE_BUDGET: usize = 8 * 1024 * 1024;

impl BackupRoot {
    pub(in crate::backups) async fn write_managed(
        &self,
        garage: &ExactStorage,
        copies: &[(StoredObject, StoredObject)],
        effect: Arc<dyn Send + Sync>,
    ) -> Res<()> {
        let keys = managed_keys(copies)?;
        let ctx = Publication {
            _effect: effect,
            runtime: Handle::current(),
        };
        let (root, hold) = (self.clone(), ctx.clone());
        let entries = disk(move || prepare_managed(&root, keys, hold)).await?;
        let budget = Arc::new(Semaphore::new(MANAGED_COPY_BYTE_BUDGET));
        let staged: Vec<PendingFile> = stream::iter(copies.iter().zip(entries))
            .map(|((s, d), (p, e, k))| self.stage_managed(garage, p, &budget, &ctx, (s, d, k, e)))
            .buffer_unordered(MANAGED_COPY_CONCURRENCY)
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .flatten()
            .collect();
        let root = self.clone();
        disk(move || publish_staged(&root, staged, ctx)).await
    }
    async fn stage_managed(
        &self,
        garage: &ExactStorage,
        parents: Arc<Vec<StdFile>>,
        budget: &Arc<Semaphore>,
        ctx: &Publication,
        (src, dst, key, exists): (&StoredObject, &StoredObject, BackupKey, bool),
    ) -> Res<Option<PendingFile>> {
        if exists {
            let (root, p, exp, hold) = (self.clone(), parents, dst.proof, ctx.clone());
            let ok = disk(move || verify_existing(&root, &p, &key, exp, hold)).await?;
            return ok.then_some(None).ok_or(Error::Changed);
        }
        let n = dst.proof.bytes.clamp(1, INLINE_OBJECT_LIMIT) as u32;
        let _p = budget
            .clone()
            .acquire_many_owned(n)
            .await
            .map_err(unproved)?;
        let (body, _) = garage.open(src).await.map_err(|e| map_open_err(e, &key))?;
        let spec = (parents, key, dst.proof, Some(ctx.clone()));
        self.stage_reader(spec, body.into_async_read())
            .await
            .map(Some)
    }
}
type PreparedTarget = (Arc<Vec<StdFile>>, bool, BackupKey);
fn publish_staged(root: &BackupRoot, mut staged: Vec<PendingFile>, _pub: Publication) -> Res<()> {
    if staged.is_empty() {
        return Ok(());
    }
    let files: Vec<_> = staged.iter_mut().filter_map(|p| p.staged.take()).collect();
    sync_batch(&root.directory, &files)?;
    drop(files);
    staged.iter_mut().try_for_each(PendingFile::publish)?;
    let mut prev = None;
    for p in &staged {
        let ptr = Arc::as_ptr(p.parents());
        if prev.replace(ptr) != Some(ptr) {
            sync(last_parent(p.parents()))?;
        }
    }
    sync_parents(&root.directory, staged[0].parents())
}
fn resolve_parents(
    root: &BackupRoot,
    shared: &mut Option<Arc<Vec<StdFile>>>,
    k: &BackupKey,
) -> Res<Arc<Vec<StdFile>>> {
    if !k.is_managed_backup() {
        return Ok(Arc::new(root.parents(k, true)?.ok_or(Error::Unproved)?));
    }
    if let Some(p) = shared {
        return Ok(p.clone());
    }
    Ok(shared
        .insert(Arc::new(root.parents(k, true)?.ok_or(Error::Unproved)?))
        .clone())
}
fn prepare_managed(root: &BackupRoot, keys: Vec<BackupKey>, _hold: Publication) -> Res<Vec<PreparedTarget>> {
    let mut shared: Option<Arc<Vec<StdFile>>> = None;
    keys.into_iter()
        .map(|k| {
            let parents = resolve_parents(root, &mut shared, &k)?;
            let exists = file_at(last_parent(&parents), &k.name)?.is_some();
            Ok((parents, exists, k))
        })
        .collect()
}
fn map_open_err(err: Error, key: &BackupKey) -> Error {
    match err {
        Error::Storage(crate::backend::Error::Missing) => key
            .object_id()
            .map_or(Error::Unproved, Error::CaptureSourceMissing),
        other => other,
    }
}
fn verify_existing(
    root: &BackupRoot,
    p: &[StdFile],
    k: &BackupKey,
    e: FileProof,
    _h: Publication,
) -> Res<bool> {
    let Some(f) = file_at(last_parent(p), &k.name)? else {
        return Ok(false);
    };
    verify_age_file(&root.identity, &f, e)?;
    evict_page_cache(&f);
    Ok(true)
}
fn managed_keys(copies: &[(StoredObject, StoredObject)]) -> Res<Vec<BackupKey>> {
    let (_, first) = copies.first().ok_or(Error::Forbidden)?;
    let dir = BackupKey::new(&first.locator)?;
    let ordered = copies
        .windows(2)
        .all(|p| p[0].1.locator.key() < p[1].1.locator.key());
    let valid_first = dir.is_managed_backup() || dir.is_sealed_object();
    if copies.len() > ExactStorage::MANAGED_COPY_BATCH || !valid_first || !ordered {
        return Err(Error::Forbidden);
    }
    copies
        .iter()
        .map(|(src, dst)| {
            let key = BackupKey::new(&dst.locator)?;
            let same = if dir.is_managed_backup() {
                key.parents == dir.parents
            } else {
                key.is_sealed_object()
            };
            (src.proof == dst.proof && same)
                .then_some(key)
                .ok_or(Error::Forbidden)
        })
        .collect()
}
