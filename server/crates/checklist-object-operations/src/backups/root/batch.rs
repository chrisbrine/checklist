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
        let (parents, entries) = disk(move || {
            let _hold = hold;
            let parents = Arc::new(root.parents(&keys[0], true)?.ok_or(Error::Unproved)?);
            let p = last_parent(&parents);
            let rows = keys
                .into_iter()
                .map(|k| Ok((file_at(p, &k.name)?.is_some(), k)))
                .collect::<Res<Vec<_>>>()?;
            Ok((parents, rows))
        })
        .await?;
        let budget = Arc::new(Semaphore::new(MANAGED_COPY_BYTE_BUDGET));
        let mut staged: Vec<PendingFile> = stream::iter(copies.iter().zip(entries))
            .map(|((s, d), (e, k))| {
                self.stage_managed(garage, &parents, &budget, &ctx, (s, d, k, e))
            })
            .buffer_unordered(MANAGED_COPY_CONCURRENCY)
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .flatten()
            .collect();
        let root = self.clone();
        disk(move || {
            let _pub = ctx;
            let files: Vec<_> = staged.iter_mut().filter_map(|p| p.staged.take()).collect();
            sync_batch(last_parent(&parents), &files)?;
            drop(files);
            staged.into_iter().try_for_each(|mut p| p.publish())?;
            sync_parents(&root.directory, &parents)
        })
        .await
    }
    async fn stage_managed(
        &self,
        garage: &ExactStorage,
        parents: &Arc<Vec<StdFile>>,
        budget: &Arc<Semaphore>,
        ctx: &Publication,
        (src, dst, key, exists): (&StoredObject, &StoredObject, BackupKey, bool),
    ) -> Res<Option<PendingFile>> {
        if exists {
            let (root, p, exp, hold) = (self.clone(), parents.clone(), dst.proof, ctx.clone());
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
        let spec = (parents.clone(), key, dst.proof, Some(ctx.clone()));
        self.stage_reader(spec, body.into_async_read())
            .await
            .map(Some)
    }
}
fn map_open_err(err: Error, key: &BackupKey) -> Error {
    match err {
        Error::Storage(crate::backend::Error::Missing) => {
            uuid::Uuid::try_parse_ascii(key.name.as_bytes())
                .map_or(Error::Unproved, Error::CaptureSourceMissing)
        }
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
    if copies.len() > ExactStorage::MANAGED_COPY_BATCH
        || dir.parents[3].as_c_str() != c"managed"
        || !ordered
    {
        return Err(Error::Forbidden);
    }
    copies
        .iter()
        .map(|(src, dst)| {
            let key = BackupKey::new(&dst.locator)?;
            (src.proof == dst.proof && key.parents == dir.parents)
                .then_some(key)
                .ok_or(Error::Forbidden)
        })
        .collect()
}
