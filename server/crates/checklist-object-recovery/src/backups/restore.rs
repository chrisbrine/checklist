use super::Error;
use sqlx::{AssertSqlSafe, Connection, PgConnection, postgres::PgConnectOptions};
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
};
use uuid::Uuid;

/// The administrative connection is private to recovery. The libpq service
/// used by pg_restore must name the same isolated PostgreSQL target.
pub struct PgRestore {
    options: PgConnectOptions,
    program: PathBuf,
    service: PathBuf,
}

impl PgRestore {
    pub fn load(scratch: &Path, dump_program: &Path, service: &Path) -> Result<Self, Error> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(scratch.join("restore-postgres"))
            .map_err(|_| Error::Forbidden)?;
        let metadata = file.metadata().map_err(|_| Error::Forbidden)?;
        if !metadata.is_file() || metadata.mode() & 0o077 != 0 || metadata.len() > 4096 {
            return Err(Error::Forbidden);
        }
        let mut text = String::new();
        file.take(4097)
            .read_to_string(&mut text)
            .map_err(|_| Error::Forbidden)?;
        if text.len() > 4096
            || !text.trim().starts_with("postgresql://") && !text.trim().starts_with("postgres://")
        {
            return Err(Error::Forbidden);
        }
        let options: PgConnectOptions = text.trim().parse().map_err(|_| Error::Forbidden)?;
        Ok(Self {
            options,
            program: dump_program.with_file_name("pg_restore"),
            service: service.into(),
        })
    }

    pub async fn restore<T>(
        &self,
        id: Uuid,
        dump: &Path,
        keep: bool,
        verify: impl AsyncFnOnce(&mut PgConnection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let database = format!("checklist_restore_{}", id.simple());
        let mut admin = PgConnection::connect_with(&self.options)
            .await
            .map_err(Error::from)?;
        // The name is generated from a UUID. A collision cannot reuse or drop
        // an existing database. Block connections until public access is revoked.
        sqlx::query(AssertSqlSafe(format!(
            "CREATE DATABASE {database} TEMPLATE template0 ALLOW_CONNECTIONS false"
        )))
        .execute(&mut admin)
        .await
        .map_err(Error::from)?;
        let result = self.load_target(&mut admin, &database, dump, verify).await;
        if !keep || result.is_err() {
            sqlx::query(AssertSqlSafe(format!("DROP DATABASE {database}")))
                .execute(&mut admin)
                .await
                .map_err(Error::from)?;
        }
        result
    }

    async fn load_target<T>(
        &self,
        admin: &mut PgConnection,
        database: &str,
        dump: &Path,
        verify: impl AsyncFnOnce(&mut PgConnection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        sqlx::raw_sql(AssertSqlSafe(format!(
            "REVOKE CONNECT ON DATABASE {database} FROM PUBLIC;
             ALTER DATABASE {database} ALLOW_CONNECTIONS true"
        )))
        .execute(admin)
        .await
        .map_err(Error::from)?;
        let status = tokio::process::Command::new(&self.program)
            .env_clear()
            .env("PGSERVICEFILE", &self.service)
            .args([
                "--no-password",
                "--no-owner",
                "--no-privileges",
                "--exit-on-error",
                "--single-transaction",
            ])
            .arg(format!(
                "--dbname=service=checklist-restore dbname={database}"
            ))
            .arg(dump)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await
            .map_err(|_| Error::Unproved)?;
        if !status.success() {
            return Err(Error::Unproved);
        }
        let mut target = PgConnection::connect_with(&self.options.clone().database(database))
            .await
            .map_err(Error::from)?;
        let result = verify(&mut target).await;
        target.close().await.map_err(Error::from)?;
        result
    }
}
