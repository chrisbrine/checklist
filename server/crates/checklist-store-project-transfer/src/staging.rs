use crate::service::StageReader;
use checklist_domain::project_transfer::{MAX_DOCUMENT, Stage, sha256};
use checklist_object_operations::backend::{BucketNames, Locator};
use checklist_store_admission::{Caller, IssuerKind, Scope, check_caller};
use checklist_store_core::{Error, Lane, Primary};
use futures_util::TryStreamExt;
use object_store::{ObjectStore, ObjectStoreExt, path::Path};
use std::sync::Arc;
use uuid::Uuid;

mod asset;
pub use asset::StagedIcon;

/// Resolve a published project-scoped upload. The configured client can
/// read the managed bucket. Neither the input argument nor the document can
/// designate a bucket, URL, local path or service credential.
pub struct ObjectStageReader {
    store: Arc<Primary>,
    bucket: Arc<dyn ObjectStore>,
    buckets: BucketNames,
}

impl ObjectStageReader {
    pub fn new(
        store: Arc<Primary>,
        bucket: Arc<dyn ObjectStore>,
        managed: &str,
        exports: &str,
    ) -> Result<Self, Error> {
        let buckets = BucketNames::new(managed, exports).map_err(|_| Error::InvalidInput)?;
        Ok(Self {
            store,
            bucket,
            buckets,
        })
    }
}

impl ObjectStageReader {
    async fn read_exact(
        &self,
        (project, kind): (&str, &str),
        (bucket, key, size, digest): (&str, &str, i64, &str),
        max_bytes: usize,
    ) -> Result<Vec<u8>, Error> {
        let size = usize::try_from(size)
            .ok()
            .filter(|size| *size <= max_bytes)
            .ok_or(Error::InvalidInput)?;
        let locator = Locator::new(bucket, key).map_err(|_| Error::InvalidInput)?;
        let prefix = format!("projects/{project}/shared/{kind}/");
        if locator.bucket() != self.buckets.managed()
            || !locator.is_final_managed()
            || !key.starts_with(&prefix)
        {
            return Err(Error::Conflict);
        }
        let path = Path::parse(locator.key()).map_err(|_| Error::InvalidInput)?;
        let response = self.bucket.get(&path).await.map_err(|_| Error::NotFound)?;
        if response.meta.size != size as u64 || response.range != (0..size as u64) {
            return Err(Error::Conflict);
        }
        let document = read_exact_stream(response, size).await?;
        if document.len() != size || sha256(&document) != digest {
            return Err(Error::Conflict);
        }
        Ok(document)
    }
}

async fn read_exact_stream(
    response: object_store::GetResult,
    size: usize,
) -> Result<Vec<u8>, Error> {
    let mut stream = response.into_stream();
    let mut document = Vec::with_capacity(size);
    while let Some(part) = stream.try_next().await.map_err(|_| Error::NotFound)? {
        if part.len() > size - document.len() {
            return Err(Error::Conflict);
        }
        document.extend_from_slice(&part);
    }
    Ok(document)
}

pub(super) struct StagedCaller<'a> {
    pub principal: &'a str,
    pub id: &'a str,
    pub generation: i64,
    pub authority_epoch: i64,
    pub project: &'a str,
    pub grant_generation: i64,
}

pub(super) fn staged_project_caller<'a>(
    caller: Caller<'a>,
    scope: Scope<'a>,
) -> Result<StagedCaller<'a>, Error> {
    let (
        Caller::Issuer {
            principal,
            id,
            kind: IssuerKind::OwnerDevice | IssuerKind::BrowserReader | IssuerKind::AgentSession,
            generation,
            authority_epoch,
        },
        Scope::Project {
            id: project,
            grant_generation,
        },
    ) = (caller, scope)
    else {
        return Err(Error::Unauthorized);
    };
    Ok(StagedCaller {
        principal,
        id,
        generation,
        authority_epoch,
        project,
        grant_generation,
    })
}

impl StageReader for ObjectStageReader {
    async fn load(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        upload: &str,
    ) -> Result<Stage, Error> {
        let StagedCaller {
            principal,
            id,
            generation,
            authority_epoch,
            project,
            grant_generation,
        } = staged_project_caller(caller, scope)?;
        let upload = Uuid::parse_str(upload).map_err(|_| Error::InvalidInput)?;
        let (mut db, current) = self.store.begin(Lane::Snapshot).await?;
        check_caller(&mut db, current.authority_epoch, caller, scope).await?;
        let (bucket, key, size, digest): (String, String, i64, String) = sqlx::query_as(
            "SELECT o.bucket,o.object_key,o.size::bigint,encode(o.sha256,'hex')
             FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
             WHERE u.id=$1 AND o.project_id=$2 AND o.ticket_id IS NULL AND o.kind='project_import'
               AND o.bucket_role='managed' AND o.state='available' AND u.state='published'
               AND u.expires_at > statement_timestamp() AND u.issuer_id=$3 AND u.principal=$4
               AND u.issuer_generation=$5 AND u.authority_epoch=$6 AND u.grant_generation=$7
               AND u.incarnation=$8
               AND NOT EXISTS(SELECT FROM checklist.object_removal_intents r
                 WHERE r.object_id=o.id AND r.state IN ('copying','verified','admitted'))",
        )
        .bind(upload)
        .bind(project)
        .bind(id)
        .bind(principal)
        .bind(generation)
        .bind(authority_epoch)
        .bind(grant_generation)
        .bind(self.store.identity().incarnation)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
        db.commit().await?;

        let document = self
            .read_exact(
                (project, "project_import"),
                (&bucket, &key, size, &digest),
                MAX_DOCUMENT,
            )
            .await?;
        Ok(Stage {
            document,
            files: Vec::new(),
        })
    }
}
