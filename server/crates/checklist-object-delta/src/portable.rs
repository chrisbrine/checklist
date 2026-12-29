use crate::{Error, Res, unproved};
use checklist_object_operations::{
    backend::Locator,
    backups::{ExactStorage, FileProof},
};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
    task::JoinSet,
};
use uuid::Uuid;

const PORTABLE_UPLOAD_CONCURRENCY: usize = 8;

#[derive(Clone, Serialize, Deserialize)]
pub struct PortablePartMeta {
    pub id: Uuid,
    pub bytes: u64,
    pub sha256: [u8; 32],
}

#[derive(Serialize)]
struct PortableManifest<'a> {
    format: &'static str,
    version: u32,
    export_id: Uuid,
    project_id: &'a str,
    parts: &'a [PortablePartMeta],
}

pub struct PortableObjectSpec<'a> {
    pub id: Uuid,
    pub locator: &'a Locator,
    pub proof: FileProof,
}

pub fn build_portable_specs<'a>(
    items: &'a [(PortablePartMeta, Locator)],
    manifest: &'a PortablePartMeta,
    m_loc: &'a Locator,
) -> Vec<PortableObjectSpec<'a>> {
    items
        .iter()
        .map(|(p, l)| PortableObjectSpec {
            id: p.id,
            locator: l,
            proof: FileProof {
                bytes: p.bytes,
                sha256: p.sha256,
            },
        })
        .chain(std::iter::once(PortableObjectSpec {
            id: manifest.id,
            locator: m_loc,
            proof: FileProof {
                bytes: manifest.bytes,
                sha256: manifest.sha256,
            },
        }))
        .collect()
}

pub fn portable_item(
    storage: &ExactStorage,
    operation: Uuid,
    ordinal: usize,
    proof: FileProof,
) -> Res<(PortablePartMeta, Locator)> {
    let encoded = serde_json::to_vec(&(operation, ordinal)).map_err(unproved)?;
    let mut raw: [u8; 16] = digest(&SHA256, &encoded).as_ref()[..16]
        .try_into()
        .expect("UUID bytes");
    raw[6] = (raw[6] & 0x0f) | 0x80;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    let id = Uuid::from_bytes(raw);
    let locator = storage.locator(&format!("portable/{operation}/{id}"))?;
    let part = PortablePartMeta {
        id,
        bytes: proof.bytes,
        sha256: proof.sha256,
    };
    Ok((part, locator))
}

pub fn encode_portable_manifest(
    version: u32,
    export_id: Uuid,
    project_id: &str,
    parts: &[PortablePartMeta],
) -> Res<Vec<u8>> {
    serde_json::to_vec(&PortableManifest {
        format: "portable_export",
        version,
        export_id,
        project_id,
        parts,
    })
    .map_err(unproved)
}

struct ObjectColumns<'a> {
    ids: Vec<Uuid>,
    buckets: Vec<&'a str>,
    keys: Vec<&'a str>,
    sizes: Vec<i64>,
    hashes: Vec<&'a [u8]>,
}

fn object_columns<'a>(items: &'a [PortableObjectSpec<'a>]) -> ObjectColumns<'a> {
    ObjectColumns {
        ids: items.iter().map(|i| i.id).collect(),
        buckets: items.iter().map(|i| i.locator.bucket()).collect(),
        keys: items.iter().map(|i| i.locator.key()).collect(),
        sizes: items.iter().map(|i| i.proof.bytes as i64).collect(),
        hashes: items.iter().map(|i| i.proof.sha256.as_slice()).collect(),
    }
}

fn bind_query_as<'q, O>(
    query: sqlx::query::QueryAs<'q, sqlx::Postgres, O, sqlx::postgres::PgArguments>,
    cols: &'q ObjectColumns<'q>,
) -> sqlx::query::QueryAs<'q, sqlx::Postgres, O, sqlx::postgres::PgArguments> {
    query
        .bind(&cols.ids)
        .bind(&cols.buckets)
        .bind(&cols.keys)
        .bind(&cols.sizes)
        .bind(&cols.hashes)
}

async fn exec_columns<'q>(
    tx: &mut PgConnection,
    query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    cols: &'q ObjectColumns<'q>,
) -> Res<u64> {
    Ok(query
        .bind(&cols.ids)
        .bind(&cols.buckets)
        .bind(&cols.keys)
        .bind(&cols.sizes)
        .bind(&cols.hashes)
        .execute(tx)
        .await?
        .rows_affected())
}

pub async fn register_portable_objects(
    db: &mut PgConnection,
    items: &[PortableObjectSpec<'_>],
) -> Res<()> {
    let cols = object_columns(items);
    let mut tx = db.begin().await?;
    exec_columns(
        &mut tx,
        sqlx::query(
            "INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,bucket_role,
                   object_key,display_name,size,sha256,state,created_at,updated_at)
             SELECT p.id,p.id,'export',1,1,p.bucket,'portable_export',p.key,'export',p.size,p.sha256,
                    'verifying',clock_timestamp(),clock_timestamp()
             FROM unnest($1::uuid[],$2::text[],$3::text[],$4::bigint[],$5::bytea[])
                  AS p(id,bucket,key,size,sha256)
             ON CONFLICT(id) DO NOTHING",
        ),
        &cols,
    )
    .await?;
    let (matched,): (i64,) = bind_query_as(
        sqlx::query_as(
            "SELECT count(*) FROM checklist.objects o
             JOIN unnest($1::uuid[],$2::text[],$3::text[],$4::bigint[],$5::bytea[])
                  AS p(id,bucket,key,size,sha256)
               ON (o.id,o.bucket,o.object_key,o.size,o.sha256)=(p.id,p.bucket,p.key,p.size,p.sha256)
             WHERE o.state IN ('available','verifying') AND o.kind='export'
               AND o.bucket_role='portable_export' AND o.provider_version IS NULL AND o.object_version=1",
        ),
        &cols,
    )
    .fetch_one(&mut *tx)
    .await?;
    if matched != items.len() as i64 {
        return Err(Error::Changed);
    }
    tx.commit().await?;
    Ok(())
}

pub async fn mark_portable_available(
    db: &mut PgConnection,
    items: &[PortableObjectSpec<'_>],
) -> Res<()> {
    let cols = object_columns(items);
    let mut tx = db.begin().await?;
    let changed = exec_columns(
        &mut tx,
        sqlx::query(
            "UPDATE checklist.objects o SET state='available',updated_at=clock_timestamp()
             FROM unnest($1::uuid[],$2::text[],$3::text[],$4::bigint[],$5::bytea[])
                  AS p(id,bucket,key,size,sha256)
             WHERE o.id=p.id AND o.state IN ('verifying','available') AND o.bucket=p.bucket
               AND o.object_key=p.key AND o.size=p.size AND o.sha256=p.sha256
               AND o.provider_version IS NULL AND o.object_version=1",
        ),
        &cols,
    )
    .await?;
    if changed != items.len() as u64 {
        return Err(Error::Changed);
    }
    tx.commit().await?;
    Ok(())
}

pub async fn upload_portable_parts(
    storage: &ExactStorage,
    file: &mut File,
    items: &[PortableObjectSpec<'_>],
    manifest: (&Locator, FileProof, &[u8]),
) -> Res<()> {
    file.rewind().await.map_err(unproved)?;
    let mut set = JoinSet::new();
    for item in items {
        if set.len() >= PORTABLE_UPLOAD_CONCURRENCY {
            set.join_next()
                .await
                .ok_or(Error::Unproved)?
                .map_err(unproved)??;
        }
        let mut bytes = vec![0u8; item.proof.bytes as usize];
        file.read_exact(&mut bytes).await.map_err(unproved)?;
        let (store, loc, proof) = (storage.clone(), item.locator.clone(), item.proof);
        set.spawn(async move { store.ensure_bytes(&loc, &bytes, proof).await });
    }
    while let Some(res) = set.join_next().await {
        res.map_err(unproved)??;
    }
    storage
        .ensure_bytes(manifest.0, manifest.2, manifest.1)
        .await
}
