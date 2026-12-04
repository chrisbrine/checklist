use super::{Commit, CopyResult, CopyState, Error, ObjectProof, backend, read_back};
use crate::versions::Kind;
use checklist_store_media_inspection::normalize_project_icon;
use ring::digest::{SHA256, digest};

pub(super) async fn copy<'a>(
    maintenance: &backend::Maintenance,
    commit: &'a Commit,
) -> Result<CopyResult<'a>, Error> {
    let mut copied = CopyResult {
        commit,
        state: Some(CopyState::Unusable),
        normalized: None,
    };
    let bytes = match maintenance
        .read_staging(&commit.staged, &commit.proof, Kind::ProjectIcon.max_bytes())
        .await
    {
        Ok(bytes) => bytes,
        Err(backend::Error::Unverified | backend::Error::Missing) => return Ok(copied),
        Err(error) => return Err(error.into()),
    };
    let normalized = tokio::task::spawn_blocking(move || normalize_project_icon(&bytes))
        .await
        .map_err(|_| backend::Error::Store)?;
    let thumbnail = match normalized {
        Ok(bytes) => bytes,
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
    let state = match maintenance
        .finalize_icon(
            (&commit.staged, &commit.destination),
            (&commit.proof, &proof),
            thumbnail,
        )
        .await
    {
        Ok(()) => CopyState::Verified,
        Err(backend::Error::Unverified) => CopyState::Unusable,
        Err(backend::Error::Missing | backend::Error::Store | backend::Error::Conflict) => {
            read_back(maintenance, &commit.destination, &proof).await?
        }
        Err(error) => return Err(error.into()),
    };
    copied.state = Some(state);
    copied.normalized = Some(proof);
    Ok(copied)
}
