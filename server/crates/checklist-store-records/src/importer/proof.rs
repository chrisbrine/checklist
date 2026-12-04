use super::{
    Destination, Digest, Error, Importer, Result, canonical, digest, digest_text, files::Root,
    parse,
};
use ring::digest::{Context, SHA256};
use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use std::{
    fs::File,
    io::{BufReader, Read},
    os::fd::AsRawFd,
    path::Path,
};
use time::OffsetDateTime;
use uuid::Uuid;

mod enrollment;
mod verification;
pub use enrollment::CutoverOwner;
use verification::verification_target;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signed<T> {
    pub statement: T,
    /// Fixed-width P-256 ECDSA signature (64 bytes).
    pub signature: Vec<u8>,
}

impl<T: Serialize> Signed<T> {
    pub fn message(purpose: &str, statement: &T) -> Result<Vec<u8>> {
        canonical(&("checklist-private-move-v1", purpose, statement))
    }

    pub fn evidence_digest(&self) -> Result<Digest> {
        Ok(digest(&canonical(self)?))
    }

    pub(super) fn verify(&self, purpose: &str, key: &[u8]) -> Result<()> {
        verify(
            key,
            &Self::message(purpose, &self.statement)?,
            &self.signature,
        )
    }
}

pub(super) fn verify(key: &[u8], message: &[u8], signature: &[u8]) -> Result<()> {
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key)
        .verify(message, signature)
        .map_err(|_| Error::Unproved("signature"))
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndependentVerification {
    pub destination: Destination,
    pub source_snapshot: Digest,
    pub source_incarnation: Uuid,
    pub source_fence: Uuid,
    pub source_fence_digest: Digest,
    pub manifest_digest: Digest,
    /// Digest of the committed projection and the current verification identity.
    pub projected_digest: Digest,
    pub target_graph_digest: Digest,
    pub discrepancies: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CutoverApproval {
    pub verification_digest: Digest,
    pub destination: Destination,
    pub owner_device: String,
    pub owner_generation: i64,
    /// Legacy signed field retained for wire compatibility. It does not gate promotion.
    pub expires_at: String,
}

impl Importer {
    /// Only the current destination owner's signed decision and an independent
    /// verifier can enable admission. The exact read-only fence stays pinned
    /// throughout the destination transaction. There is no source write handle.
    pub async fn promote(
        &self,
        independent_verifier_key: &[u8],
        source_fence: &Path,
        setup: Option<&CutoverOwner>,
        verification: &Signed<IndependentVerification>,
        approval: &Signed<CutoverApproval>,
    ) -> Result<()> {
        verification.verify("independent-verification", independent_verifier_key)?;
        let seal = &verification.statement;
        let owner = &approval.statement;
        let verification_digest = verification.evidence_digest()?;
        if seal.source_snapshot != self.bundle.snapshot
            || seal.source_incarnation != self.bundle.incarnation
            || seal.source_fence != self.bundle.fence
            || seal.source_fence_digest != self.fence.exact
            || seal.manifest_digest != self.bundle.manifest
            || seal.destination != self.destination
            || seal.discrepancies != 0
            || seal.target_graph_digest == [0; 32]
            || owner.verification_digest != verification_digest
            || owner.destination != self.destination
        {
            return Err(Error::Unproved(
                "exact independent verification and owner decision",
            ));
        }
        let fence = SourceFence::lock(source_fence, self.fence.exact)?;
        self.verify_namespace(false).await?;
        let (mut tx, mode) = self.begin().await?;
        self.require_capture(&mut tx).await?;
        let exact = digest(&canonical(&(verification, approval))?);
        let recorded = verification_target(&mut tx).await?;
        if recorded.binding != seal.projected_digest {
            return Err(Error::Unproved("current verification run and namespace"));
        }
        if mode != "read_only" || recorded.approved.is_some() {
            return Err(Error::Fenced);
        }
        approve_owner(&mut tx, setup, approval, independent_verifier_key).await?;
        self.record_promotion(&mut tx, exact).await?;
        fence.recheck()?;
        tx.commit().await?;
        Ok(())
    }

    async fn record_promotion(&self, db: &mut PgConnection, exact: Digest) -> Result<()> {
        sqlx::query("UPDATE checklist.move_import SET approved_evidence=$1")
            .bind(&exact[..])
            .execute(&mut *db)
            .await?;
        let promoted: Option<time::OffsetDateTime> = sqlx::query_scalar(
            "UPDATE checklist.promotion_boundary SET promoted_at=clock_timestamp()
             WHERE source_snapshot_id=$1 AND source_fence_id=$2 AND target_incarnation=$3
               AND promoted_at IS NULL AND NOT semantic_write_seen AND NOT external_effect_admitted
               AND NOT EXISTS (SELECT FROM checklist.events_default)
             RETURNING promoted_at",
        )
        .bind(&self.bundle.snapshot[..])
        .bind(self.bundle.fence)
        .bind(self.destination.incarnation)
        .fetch_optional(&mut *db)
        .await?;
        let cutover = promoted.ok_or(Error::Unproved("intact target promotion boundary"))?;
        start_cutover_replay(db, cutover).await?;
        sqlx::query("UPDATE checklist.installation SET admission_mode='writable'")
            .execute(&mut *db)
            .await?;
        Ok(())
    }
}

async fn approve_owner(
    db: &mut PgConnection,
    setup: Option<&CutoverOwner>,
    approval: &Signed<CutoverApproval>,
    verifier: &[u8],
) -> Result<()> {
    if let Some(owner) = setup {
        return owner.enroll(db, approval, verifier).await;
    }
    let decision = &approval.statement;
    let (principal, key) = owner_key(db, &decision.owner_device, decision.owner_generation).await?;
    if key == verifier || principal.is_empty() {
        return Err(Error::Unproved(
            "independent verifier must be distinct from owner device",
        ));
    }
    approval.verify("owner-cutover-approval", &key)
}

async fn start_cutover_replay(db: &mut PgConnection, cutover: time::OffsetDateTime) -> Result<()> {
    let deadline = cutover
        .checked_add(time::Duration::days(30))
        .ok_or(Error::Invalid("cutover replay deadline overflow"))?;
    sqlx::query(
        "UPDATE checklist.commands SET replay_until=$1
         WHERE legacy_digest IS NOT NULL AND state IN ('succeeded','failed') AND replay_until IS NULL",
    )
    .bind(deadline)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.operations SET interruption_replay_until=$1
         WHERE legacy_intent_digest IS NOT NULL AND interruption_replay_until='infinity'::timestamptz",
    )
    .bind(deadline)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn owner_key(
    db: &mut PgConnection,
    issuer: &str,
    generation: i64,
) -> Result<(String, Vec<u8>)> {
    let row: (String, Vec<u8>) = sqlx::query_as(
        "SELECT i.principal::text,k.public_key FROM checklist.issuer_bindings i
         JOIN checklist.issuer_keys k ON k.issuer_id=i.id AND k.generation=i.generation
         WHERE i.id=$1 AND i.generation=$2 AND i.kind='owner_device' AND i.revoked_at IS NULL
           AND k.purpose='owner_signing' AND k.revoked_at IS NULL
         FOR SHARE OF i,k",
    )
    .bind(issuer)
    .bind(generation)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unproved("current owner signing key"))?;
    Ok(row)
}

pub(super) async fn require_fresh(db: &mut PgConnection, expiry: &str) -> Result<()> {
    let expires = super::bundle::timestamp(expiry)?;
    let now: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(db)
        .await?;
    if expires <= now || expires - now > time::Duration::minutes(30) {
        return Err(Error::Unproved("fresh bounded operator decision"));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    format: String,
    version: u32,
    fence_id: Uuid,
    source_incarnation: Uuid,
    source_manifest_sha256: String,
    captured_at: String,
}

pub struct CaptureProof<'a> {
    pub manifest: &'a Path,
    pub fence: &'a Path,
    pub approved_fence_digest: Digest,
}

pub(super) struct SourceFence {
    _file: File,
    root: Root,
    name: String,
    pub(super) exact: Digest,
    statement: Marker,
}

impl SourceFence {
    pub(super) fn prove(proof: CaptureProof<'_>, bundle: &super::Bundle) -> Result<(Self, Digest)> {
        let fence = Self::lock(proof.fence, proof.approved_fence_digest)?;
        let statement = &fence.statement;
        if statement.fence_id != bundle.fence
            || statement.source_incarnation != bundle.incarnation
            || super::bundle::timestamp(&statement.captured_at)? != bundle.captured_at
        {
            return Err(Error::Unproved("durable source fence lineage"));
        }
        let (scope, manifest) = capture_scope(proof.manifest)?;
        if manifest != digest_text(&statement.source_manifest_sha256)?
            || bundle.fingerprint
                != digest(&canonical(&serde_json::json!({
                    "store_id": scope.store_id,
                    "capture_operation_id": scope.operation_id,
                    "capture_manifest_sha256": super::hex(&manifest),
                    "sqlite_sha256": scope.sqlite_digest,
                    "sqlite_bytes": scope.sqlite_bytes.to_string(),
                }))?)
        {
            return Err(Error::Unproved(
                "marker must name the exporter-bound source capture",
            ));
        }
        Ok((fence, manifest))
    }

    fn lock(path: &Path, expected: Digest) -> Result<Self> {
        let parent = path.parent().ok_or(Error::Invalid("source fence path"))?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(Error::Invalid("source fence name"))?;
        let root = Root::open(parent)?;
        let mut file = root.file(name)?;
        unsafe extern "C" {
            fn flock(fd: std::ffi::c_int, operation: std::ffi::c_int) -> std::ffi::c_int;
        }
        // SAFETY: The file is open and held by SourceFence until after commit.
        // LOCK_SH | LOCK_NB refuses a fence undergoing an exclusive change.
        if unsafe { flock(file.as_raw_fd(), 1 | 4) } != 0 {
            return Err(Error::Unproved("source fence lock"));
        }
        let bytes = marker_bytes(&mut file, expected)?;
        let statement: Marker = parse(&bytes)?;
        if statement.format != "checklist-source-fence" || statement.version != 1 {
            return Err(Error::Invalid("source fence format"));
        }
        digest_text(&statement.source_manifest_sha256)?;
        Ok(Self {
            _file: file,
            root,
            name: name.into(),
            exact: expected,
            statement,
        })
    }

    pub(super) fn recheck(&self) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let mut current = self.root.file(&self.name)?;
        let pinned = self._file.metadata()?;
        let reopened = current.metadata()?;
        if (pinned.dev(), pinned.ino()) != (reopened.dev(), reopened.ino()) {
            return Err(Error::Unproved("source fence was replaced"));
        }
        marker_bytes(&mut current, self.exact)?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct CaptureScope {
    #[serde(rename = "storeID")]
    store_id: String,
    #[serde(rename = "operationID")]
    operation_id: String,
    #[serde(rename = "databaseSHA256")]
    sqlite_digest: String,
    #[serde(rename = "databaseSize")]
    sqlite_bytes: u64,
}

fn capture_scope(path: &Path) -> Result<(CaptureScope, Digest)> {
    const LIMIT: u64 = 512 * 1024 * 1024;
    let parent = path
        .parent()
        .ok_or(Error::Invalid("source manifest path"))?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(Error::Invalid("source manifest name"))?;
    let file = Root::open(parent)?.file(name)?;
    if file.metadata()?.len() > LIMIT {
        return Err(Error::Invalid("source manifest size"));
    }
    // Hash the same bounded byte stream parsed for the 7Aa fingerprint preimage.
    let mut reader = HashReader {
        inner: file.take(LIMIT + 1),
        hash: Context::new(&SHA256),
    };
    let scope = serde_json::from_reader(BufReader::new(&mut reader))
        .map_err(|_| Error::Invalid("source capture manifest"))?;
    if reader.inner.limit() == 0 {
        return Err(Error::Invalid("source manifest size"));
    }
    Ok((scope, super::finish(reader.hash)))
}

struct HashReader<R> {
    inner: R,
    hash: Context,
}

impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(bytes)?;
        self.hash.update(&bytes[..count]);
        Ok(count)
    }
}

fn marker_bytes(file: &mut File, expected: Digest) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(16_385).read_to_end(&mut bytes)?;
    if bytes.len() > 16_384 || digest(&bytes) != expected {
        return Err(Error::Unproved("source fence bytes"));
    }
    Ok(bytes)
}
