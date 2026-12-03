use super::{Error, ExportReceipt, FORMAT, PreparedExport};
use crate::versions::Issuer;
use sqlx::PgConnection;

impl PreparedExport {
    /// Call only inside the shared operation terminal callback. Recheck the
    /// same project authority, digest, incarnation and exact staged parts.
    pub async fn publish(&self, db: &mut PgConnection) -> Result<ExportReceipt, Error> {
        let current = Issuer {
            id: &self.issuer,
            owner: true,
            capability: "backup_export",
            write: true,
        }
        .lock(db, &self.project)
        .await
        .map_err(|_| Error::Forbidden)?;
        if current.incarnation != self.incarnation
            || current.principal != self.principal
            || current.issuer_generation != self.issuer_generation
            || current.grant_generation != self.grant_generation
        {
            return Err(Error::Forbidden);
        }
        let existing:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.operations WHERE id=$1 AND incarnation=$2 AND method='backup_export'
                           AND state='running' AND project_id=$3 AND principal=$4 AND intent#>>'{args,backup_id}'=$5)",
        ).bind(self.id).bind(self.incarnation).bind(&self.project).bind(&self.principal)
            .bind(self.backup.to_string()).fetch_one(&mut *db).await?;
        if !existing {
            return Err(Error::Forbidden);
        }
        let expected: Vec<_> = std::iter::once(&self.manifest)
            .chain(self.parts.iter())
            .collect();
        let ids: Vec<_> = expected.iter().map(|part| part.id).collect();
        let sizes: Vec<_> = expected.iter().map(|part| part.bytes as i64).collect();
        let hashes: Vec<_> = expected.iter().map(|part| part.sha256.to_vec()).collect();
        let count:i64=sqlx::query_scalar(
            "SELECT count(*) FROM checklist.objects o
             JOIN unnest($1::uuid[],$2::bigint[],$3::bytea[]) AS part(id,size,sha256)
               ON (o.id,o.size,o.sha256)=(part.id,part.size,part.sha256)
             WHERE o.bucket_role='portable_export' AND o.state='available'
               AND o.provider_version IS NULL AND o.object_key='portable/' || $4 || '/' || o.id::text",
        ).bind(&ids).bind(sizes).bind(hashes).bind(self.id.to_string()).fetch_one(&mut *db).await?;
        if count != ids.len() as i64 {
            return Err(Error::Unproved);
        }
        sqlx::query(
            "INSERT INTO checklist.portable_exports(id,backup_id,principal,scope_digest,incarnation,format_version,
                      manifest_object,manifest_digest,published_at,project_id,issuer_id,issuer_generation,grant_generation)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,clock_timestamp(),$9,$10,$11,$12)",
        ).bind(self.id).bind(self.backup.to_string()).bind(&self.principal).bind(self.scope.as_slice())
            .bind(self.incarnation).bind(FORMAT as i32).bind(self.manifest.id).bind(self.manifest.sha256.as_slice())
            .bind(&self.project).bind(&self.issuer).bind(self.issuer_generation).bind(self.grant_generation)
            .execute(&mut *db).await?;
        sqlx::query(
            "INSERT INTO checklist.portable_export_items(export_id,object_id,ordinal)
             SELECT $1,object_id,ordinal-1 FROM unnest($2::uuid[]) WITH ORDINALITY AS part(object_id,ordinal)",
        ).bind(self.id).bind(ids).execute(db).await?;
        Ok(ExportReceipt {
            export_id: self.id,
            manifest_id: self.manifest.id,
            manifest_sha256: crate::versions::hash_text(&self.manifest.sha256),
            part_count: self.parts.len(),
        })
    }
}
