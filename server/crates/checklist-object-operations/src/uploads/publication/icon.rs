use super::{Commit, CopyResult, CopyState, Error, ObjectProof, backend, read_back};
use crate::versions::Kind;
use checklist_store_media_inspection::{IconError, PreparedProjectIcon};
use ring::digest::{SHA256, digest};
use tokio::sync::OwnedSemaphorePermit;

type ReservedThumbnail = (Vec<u8>, OwnedSemaphorePermit);

pub(super) async fn copy<'a>(
    maintenance: &backend::Maintenance,
    commit: &'a Commit,
    reserve: impl FnOnce(usize) -> Option<OwnedSemaphorePermit>,
) -> Result<CopyResult<'a>, Error> {
    let mut copied = CopyResult {
        commit,
        state: Some(CopyState::Unusable),
        normalized: None,
        head: None,
    };
    let bytes = match maintenance
        .read_staging(&commit.staged, &commit.proof, Kind::ProjectIcon.max_bytes())
        .await
    {
        Ok(bytes) => bytes,
        Err(backend::Error::Unverified | backend::Error::Missing) => return Ok(copied),
        Err(error) => return Err(error.into()),
    };
    let normalized = decode(bytes, reserve).await?;
    let (thumbnail, permit) = match normalized {
        Ok(thumbnail) => thumbnail,
        Err(error) => {
            copied.state = Some(CopyState::InvalidIcon(error));
            return Ok(copied);
        }
    };
    let proof = ObjectProof {
        bytes: thumbnail.len() as u64,
        sha256: digest(&SHA256, &thumbnail)
            .as_ref()
            .try_into()
            .expect("SHA-256"),
    };
    let finalized = maintenance
        .finalize_icon(
            (&commit.staged, &commit.destination),
            (&commit.proof, &proof),
            thumbnail,
        )
        .await;
    drop(permit);
    let state = match finalized {
        Ok(()) => CopyState::Verified,
        Err(backend::Error::Unverified) => CopyState::Unusable,
        Err(backend::Error::Missing | backend::Error::Store | backend::Error::Conflict) => {
            read_back(maintenance, &commit.destination, &proof).await?.0
        }
        Err(error) => return Err(error.into()),
    };
    copied.state = Some(state);
    copied.normalized = Some(proof);
    Ok(copied)
}

async fn decode(
    bytes: Vec<u8>,
    reserve: impl FnOnce(usize) -> Option<OwnedSemaphorePermit>,
) -> Result<Result<ReservedThumbnail, IconError>, Error> {
    let prepared = tokio::task::spawn_blocking(move || PreparedProjectIcon::prepare(bytes))
        .await
        .map_err(|_| backend::Error::Store)?;
    let icon = match prepared {
        Ok(icon) => icon,
        Err(error) => return Ok(Err(error)),
    };
    decode_reserved(icon, reserve).await
}

async fn decode_reserved(
    icon: PreparedProjectIcon,
    reserve: impl FnOnce(usize) -> Option<OwnedSemaphorePermit>,
) -> Result<Result<ReservedThumbnail, IconError>, Error> {
    let permit = reserve(icon.decoded_bytes()).ok_or(Error::Rule("OBJECT_WORK_BUSY"))?;
    tokio::task::spawn_blocking(move || {
        // A dropped request cannot release memory still in use by the decoder.
        icon.normalize().map(|thumbnail| (thumbnail, permit))
    })
    .await
    .map_err(|_| backend::Error::Store.into())
}

#[cfg(test)]
mod tests;
