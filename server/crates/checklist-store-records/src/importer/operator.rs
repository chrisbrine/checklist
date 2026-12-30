//! Local process entry point. The profile is provisioned outside application ingress.

use super::{
    Destination, Error, RestoreVerification, Result, Signed, digest_text,
    fence_restored_application, files::Root, parse,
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
    verification_key_file: PathBuf,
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
    let profile: Profile = parse(&read_private(&flags.take("operator-config")?, 16_384)?)?;
    if profile.destination.build != executable_digest()? {
        return Err(Error::Unproved("profile pins the running executable build"));
    }
    if mode == "move-restore" {
        return restore_private(&profile, flags).await;
    }
    if flags.operation.as_deref() == Some("register-projection") {
        return register_projection(profile, flags).await;
    }
    Err(Error::Invalid("private operator operation"))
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
        let (flags, operation) = parse_operator_args(mode, &args[1..])?;
        Ok((mode, Self { flags, operation }))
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

fn parse_operator_args(
    mode: &str,
    args: &[OsString],
) -> Result<(BTreeMap<String, PathBuf>, Option<String>)> {
    let mut iter = args.iter();
    let mut flags = BTreeMap::new();
    let mut operation = None;
    while let Some(arg) = iter.next() {
        let value = arg
            .to_str()
            .ok_or(Error::Invalid("private operator flag"))?;
        let Some(flag) = value.strip_prefix("--") else {
            record_operator_operation(mode, value, &mut operation)?;
            continue;
        };
        let next = iter
            .next()
            .filter(|next| !next.as_encoded_bytes().starts_with(b"--"))
            .ok_or(Error::Invalid("private operator flag value"))?;
        if flags.insert(flag.to_owned(), next.into()).is_some() {
            return Err(Error::Invalid("duplicate private operator flag"));
        }
    }
    Ok((flags, operation))
}

fn record_operator_operation(
    mode: &str,
    value: &str,
    operation: &mut Option<String>,
) -> Result<()> {
    if mode != "move-import" || operation.replace(value.to_owned()).is_some() {
        return Err(Error::Invalid(
            "duplicate or unexpected private operator operation",
        ));
    }
    Ok(())
}
