//! Local process entry point. The profile is provisioned outside application ingress.

use super::{
    CaptureProof, CutoverOwner, Destination, Error, ImportStorage, Importer, RestoreVerification,
    Result, Signed, digest_text, fence_restored_application, files::Root, hex, parse,
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    destination: Destination,
    database_url_file: PathBuf,
    storage: Option<Storage>,
    staging_budget_bytes: Option<i64>,
    verification_key_file: PathBuf,
    continuity_key_file: Option<PathBuf>,
    cutover_owner: Option<OwnerProfile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerProfile {
    device: String,
    principal: String,
    signing_key_file: PathBuf,
    recovery_key_file: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Storage {
    endpoint: String,
    region: String,
    access_key_file: PathBuf,
    secret_key_file: PathBuf,
    ca_file: Option<PathBuf>,
    bucket: String,
}

/// Call only for the server's explicit local operator modes. This entry point
/// never launches ordinary ingress or a backup worker.
pub fn run_private_operator<'a>(
    args: &'a [OsString],
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + 'a>> {
    Box::pin(run_private_operator_inner(args))
}
async fn run_private_operator_inner(args: &[OsString]) -> Result<()> {
    let (mode, mut flags) = Invocation::parse(args)?;
    if flags.operation.as_deref() == Some("preflight") { return preflight(flags).await; }
    let profile: Profile = parse(&read_private(&flags.take("operator-config")?, 16_384)?)?;
    if profile.destination.build != executable_digest()? {
        return Err(Error::Unproved("profile pins the running executable build"));
    }
    if mode == "move-restore" { return restore_private(&profile, flags).await; }
    let operation = flags.operation.take().ok_or(Error::Invalid("private importer operation"))?;
    if operation == "register-projection" { return register_projection(profile, flags).await; }
    run_importer_operation(&profile, &operation, flags).await
}
async fn run_importer_operation(profile: &Profile, operation: &str, mut flags: Invocation) -> Result<()> {
    let (importer, fence) = open_importer(profile, &mut flags)?;
    match operation {
        "stage" | "project" => { flags.finish()?; run_import_phase(&importer, operation).await }
        "begin-verification" => start_private_verification(&importer, flags).await,
        "link-identity" => link_identity_private(profile, &importer, flags).await,
        "promote" => promote_private(profile, &importer, &fence, flags).await,
        _ => Err(Error::Invalid("private importer operation")),
    }
}
async fn link_identity_private(profile: &Profile, importer: &Importer, mut flags: Invocation) -> Result<()> {
    let linked = flags.signed("link-receipt")?;
    let authority = read_private(&flags.take("present-authority-signature")?, 64)?;
    flags.finish()?;
    let path = profile.continuity_key_file.as_deref().ok_or(Error::Invalid("continuity verifier key file"))?;
    importer.link_identity(&public_key(path)?, &linked, &authority).await
}

async fn preflight(mut flags: Invocation) -> Result<()> {
    let bundle = flags.take("bundle")?;
    let approved = flags.take("manifest-sha256")?;
    let digest = approved
        .to_str()
        .ok_or(Error::Invalid("approved manifest digest"))?;
    flags.finish()?;
    super::project::preflight::check(&bundle, digest_text(digest)?, executable_digest()?).await
}

async fn promote_private(
    profile: &Profile,
    importer: &Importer,
    fence: &Path,
    mut flags: Invocation,
) -> Result<()> {
    let verification = parse(&read_private(
        &flags.take("verification")?,
        16 * 1024 * 1024,
    )?)?;
    let approval = flags.signed("owner-approval")?;
    flags.finish()?;
    let key = public_key(&profile.verification_key_file)?;
    let owner = profile
        .cutover_owner
        .as_ref()
        .ok_or(Error::Invalid("pinned cutover owner profile"))?;
    let owner = CutoverOwner::new(
        owner.device.clone(),
        owner.principal.clone(),
        &public_key(&owner.signing_key_file)?,
        &public_key(&owner.recovery_key_file)?,
    )?;
    importer
        .promote(&key, fence, Some(&owner), &verification, &approval)
        .await
}

async fn start_private_verification(importer: &Importer, mut flags: Invocation) -> Result<()> {
    let digest = flags.take("verifier-build")?;
    flags.finish()?;
    let build = digest
        .to_str()
        .ok_or(Error::Invalid("verifier build digest"))?;
    let (run_id, binding) = importer.begin_verification(digest_text(build)?).await?;
    println!(
        "{}",
        serde_json::json!({
            "run_id": run_id, "verifier_build": build, "binding": hex(&binding),
        })
    );
    Ok(())
}

async fn run_import_phase(importer: &Importer, operation: &str) -> Result<()> {
    let Ok(invocation) = std::env::var("MOVE_VERIFY_INVOCATION") else {
        if operation == "stage" {
            importer.stage().await?;
            println!("{}", hex(&importer.snapshot()));
        } else {
            println!("{}", hex(&importer.project().await?));
        }
        return Ok(());
    };
    let invocation =
        uuid::Uuid::parse_str(&invocation).map_err(|_| Error::Invalid("rehearsal invocation"))?;
    let phase = "db_import";
    if operation != "project" || std::env::var("MOVE_VERIFY_PHASE").as_deref() != Ok(phase) {
        return Err(Error::Invalid("measured import phase"));
    }
    let (digest, stats) = super::measurements::record(importer.project()).await?;
    let mut measurement = stats.json();
    measurement["invocation"] = serde_json::json!(invocation);
    measurement["phase"] = phase.into();
    measurement["manifest_sha256"] = hex(&importer.bundle.manifest).into();
    measurement["digest"] = hex(&digest).into();
    println!("{measurement}");
    Ok(())
}

async fn restore_private(profile: &Profile, mut flags: Invocation) -> Result<()> {
    let signed: Signed<RestoreVerification> = flags.signed("verification")?;
    flags.finish()?;
    if signed.statement.server != profile.destination.server
        || signed.statement.destination_incarnation != profile.destination.incarnation
        || signed.statement.destination_build != profile.destination.build
    {
        return Err(Error::Conflict("restore operator profile"));
    }
    let key = public_key(&profile.verification_key_file)?;
    let pool = target_pool(&profile.database_url_file)?;
    let restored = fence_restored_application(&pool, &key, &signed).await?;
    println!("{}", restored.incarnation);
    Ok(())
}

fn open_importer(profile: &Profile, flags: &mut Invocation) -> Result<(Importer, PathBuf)> {
    let bundle = flags.take("bundle")?;
    let digest_path = flags.take("manifest-sha256")?;
    let manifest = digest_path
        .to_str()
        .ok_or(Error::Invalid("manifest SHA-256"))
        .and_then(digest_text)?;
    let capture = flags.take("capture-manifest")?;
    let fence = flags.take("source-fence")?;
    let fence_digest = flags.take("source-fence-sha256")?;
    let proof = CaptureProof {
        manifest: &capture,
        fence: &fence,
        approved_fence_digest: fence_digest
            .to_str()
            .ok_or(Error::Invalid("source fence SHA-256"))
            .and_then(digest_text)?,
    };
    let storage = profile
        .storage
        .as_ref()
        .ok_or(Error::Invalid("isolated object store profile"))?;
    let objects = storage.connect()?;
    let pool = target_pool(&profile.database_url_file)?;
    let budget = profile
        .staging_budget_bytes
        .ok_or(Error::Invalid("staging byte budget"))?;
    let importer = Importer::open(
        pool,
        objects,
        profile.destination,
        super::ApprovedBundle {
            path: &bundle,
            manifest_digest: manifest,
        },
        proof,
        budget,
    )?;

    Ok((importer, fence))
}

async fn register_projection(profile: Profile, mut flags: Invocation) -> Result<()> {
    use checklist_object_recovery::backups::{projection_spool, seal_projection};
    let project = flags.take("project")?;
    let project = project
        .to_str()
        .filter(|project| checklist_domain::identity::identifier_valid(project))
        .ok_or(Error::Invalid("project identifier"))?;
    let backup = flags.take("backup-id")?;
    let backup = backup
        .to_str()
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .ok_or(Error::Invalid("backup UUID"))?;
    let manifest = flags.take("manifest-sha256")?;
    let manifest = manifest
        .to_str()
        .ok_or(Error::Invalid("manifest SHA-256"))
        .and_then(digest_text)?;
    let scratch = flags.take("work-dir")?;
    flags.finish()?;
    let projection = projection_spool(&scratch, backup, project)
        .map_err(|_| Error::Unproved("typed portable projection spool"))?;
    let pool = target_pool(&profile.database_url_file)?;
    let mut tx = pool.begin().await?;
    let matched: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.installation WHERE server_id=$1 AND incarnation=$2
            AND admission_mode='writable' AND NOT pg_is_in_recovery() FOR SHARE)",
    )
    .bind(profile.destination.server)
    .bind(profile.destination.incarnation)
    .fetch_one(&mut *tx)
    .await?;
    if !matched {
        return Err(Error::Fenced);
    }
    seal_projection(&mut tx, project, backup, manifest, projection)
        .await
        .map_err(|_| Error::Unproved("exact portable projection basis"))?;
    tx.commit().await?;
    Ok(())
}

impl Storage {
    fn connect(&self) -> Result<ImportStorage> {
        let access = read_private(&self.access_key_file, 4096)?;
        let secret = read_private(&self.secret_key_file, 4096)?;
        let ca = self
            .ca_file
            .as_deref()
            .map(|file| read_private(file, 128 * 1024))
            .transpose()?;
        ImportStorage::connect(
            &self.endpoint,
            &self.region,
            text(&access)?,
            text(&secret)?,
            ca.as_deref(),
            &self.bucket,
        )
    }
}

fn executable_digest() -> Result<super::Digest> {
    use ring::digest::{Context, SHA256};
    let mut binary = std::fs::File::open(std::env::current_exe()?)?;
    let mut hash = Context::new(&SHA256);
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let count = binary.read(&mut buffer)?;
        if count == 0 {
            return Ok(super::finish(hash));
        }
        hash.update(&buffer[..count]);
    }
}

fn target_pool(path: &Path) -> Result<sqlx::PgPool> {
    let bytes = read_private(path, 4096)?;
    checklist_store_core::postgres::connect_lazy(text(&bytes)?)
        .map_err(|_| Error::Invalid("PostgreSQL operator profile"))
}

fn public_key(path: &Path) -> Result<[u8; 65]> {
    read_private(path, 65)?
        .try_into()
        .map_err(|_| Error::Invalid("X9.63 P-256 public key"))
}

fn read_private(path: &Path, limit: u64) -> Result<Vec<u8>> {
    if !path.is_absolute() {
        return Err(Error::Invalid("absolute private operator file path"));
    }
    let parent = path
        .parent()
        .ok_or(Error::Invalid("private operator file path"))?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(Error::Invalid("private operator file name"))?;
    let file = Root::open(parent)?.file(name)?;
    if file.metadata()?.mode() & 0o077 != 0 {
        return Err(Error::Unproved("private operator file permissions"));
    }
    let mut contents = Vec::new();
    file.take(limit + 1).read_to_end(&mut contents)?;
    if contents.len() as u64 > limit {
        return Err(Error::Invalid("private operator file size"));
    }
    Ok(contents)
}

fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes)
        .map(str::trim)
        .map_err(|_| Error::Invalid("operator configuration text"))
}

struct Invocation {
    flags: BTreeMap<String, PathBuf>,
    operation: Option<String>,
}

impl Invocation {
    fn parse(args: &[OsString]) -> Result<(&str, Self)> {
        let mode = args
            .first()
            .and_then(|item| item.to_str())
            .filter(|item| matches!(*item, "move-import" | "move-restore"))
            .ok_or(Error::Invalid("private operator mode"))?;
        let mut iter = args[1..].iter();
        let mut invocation = Self {
            flags: BTreeMap::new(),
            operation: None,
        };
        while let Some(arg) = iter.next() {
            let value = arg
                .to_str()
                .ok_or(Error::Invalid("private operator flag"))?;
            let Some(flag) = value.strip_prefix("--") else {
                invocation.set_operation(mode, value)?;
                continue;
            };
            let next = iter
                .next()
                .filter(|next| !next.as_encoded_bytes().starts_with(b"--"))
                .ok_or(Error::Invalid("private operator flag value"))?;
            if invocation
                .flags
                .insert(flag.to_owned(), next.into())
                .is_some()
            {
                return Err(Error::Invalid("duplicate private operator flag"));
            }
        }
        Ok((mode, invocation))
    }

    fn set_operation(&mut self, mode: &str, value: &str) -> Result<()> {
        if mode != "move-import" || self.operation.replace(value.to_owned()).is_some() {
            return Err(Error::Invalid(
                "duplicate or unexpected private operator operation",
            ));
        }
        Ok(())
    }

    fn take(&mut self, key: &str) -> Result<PathBuf> {
        self.flags
            .remove(key)
            .ok_or(Error::Invalid("required private operator flag"))
    }

    fn signed<T: serde::de::DeserializeOwned>(&mut self, key: &str) -> Result<Signed<T>> {
        parse(&read_private(&self.take(key)?, 64 * 1024)?)
    }

    fn finish(self) -> Result<()> {
        if self.flags.is_empty() {
            Ok(())
        } else {
            Err(Error::Invalid("unknown private operator flag"))
        }
    }
}
