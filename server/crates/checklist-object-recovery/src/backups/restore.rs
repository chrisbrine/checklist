use super::Error;
use sqlx::{
    AssertSqlSafe, Connection, PgConnection,
    postgres::{PgConnectOptions, PgSslMode},
};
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
        // Matches checklist_store_core::postgres::STATEMENT_CACHE_CAPACITY.
        let options = text
            .trim()
            .parse::<PgConnectOptions>()
            .map_err(|_| Error::Forbidden)?
            .statement_cache_capacity(1024);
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
        let (address, port, user): (Option<String>, Option<i32>, String) = sqlx::query_as(
            "SELECT host(inet_server_addr()), inet_server_port(), current_user::text",
        )
        .fetch_one(&mut admin)
        .await
        .map_err(Error::from)?;
        let mut options = self.options.clone();
        if let Some(address) = &address {
            let address: std::net::IpAddr = address.parse().map_err(|_| Error::Forbidden)?;
            let port =
                u16::try_from(port.ok_or(Error::Forbidden)?).map_err(|_| Error::Forbidden)?;
            options = options.hostaddr(address).port(port);
        }
        let target = restore_target(&self.options, (address, port), &user, &database)?;
        // The name is generated from a UUID. A collision cannot reuse or drop
        // an existing database. Block connections until public access is revoked.
        sqlx::query(AssertSqlSafe(format!(
            "CREATE DATABASE {database} TEMPLATE template0 ALLOW_CONNECTIONS false"
        )))
        .execute(&mut admin)
        .await
        .map_err(Error::from)?;
        let result = self
            .load_target(&mut admin, (&database, &target, &options), dump, verify)
            .await;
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
        target: (&str, &str, &PgConnectOptions),
        dump: &Path,
        verify: impl AsyncFnOnce(&mut PgConnection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let (database, connection, options) = target;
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
            .arg(format!("--dbname={connection}"))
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
        let mut target = PgConnection::connect_with(&options.clone().database(database))
            .await
            .map_err(Error::from)?;
        let result = verify(&mut target).await;
        target.close().await.map_err(Error::from)?;
        result
    }
}

// Explicit connection parameters override the service's routing parameters.
// Pin the address observed on the administrative connection, rather than doing
// another DNS lookup that could select a different server before the write.
fn restore_target(
    options: &PgConnectOptions,
    endpoint: (Option<String>, Option<i32>),
    user: &str,
    database: &str,
) -> Result<String, Error> {
    let (address, port) = endpoint;
    let sslmode = restore_sslmode(options, address.as_deref())?;
    let (host, address, port) = match (address, port) {
        (Some(address), Some(port)) => {
            let address: std::net::IpAddr = address.parse().map_err(|_| Error::Forbidden)?;
            let port = u16::try_from(port).map_err(|_| Error::Forbidden)?;
            if port == 0 {
                return Err(Error::Forbidden);
            }
            (options.get_host().to_owned(), address.to_string(), port)
        }
        (None, None) => {
            let socket = options.get_socket().ok_or(Error::Forbidden)?;
            let socket = socket.to_str().ok_or(Error::Forbidden)?;
            if !socket.starts_with('/') {
                return Err(Error::Forbidden);
            }
            (socket.to_owned(), String::new(), options.get_port())
        }
        _ => return Err(Error::Forbidden),
    };
    Ok(format!(
        "service=checklist-restore host={} hostaddr={} port={port} user={} dbname={} options='' sslmode={sslmode}",
        conninfo_value(&host),
        conninfo_value(&address),
        conninfo_value(user),
        conninfo_value(database),
    ))
}

fn restore_sslmode(
    options: &PgConnectOptions,
    address: Option<&str>,
) -> Result<&'static str, Error> {
    let local = address.is_none()
        || address.is_some_and(|value| {
            value
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        });
    match options.get_ssl_mode() {
        PgSslMode::VerifyFull => Ok("verify-full"),
        PgSslMode::Disable if local => Ok("disable"),
        PgSslMode::Allow if local => Ok("allow"),
        PgSslMode::Prefer if local => Ok("prefer"),
        PgSslMode::Require if local => Ok("require"),
        PgSslMode::VerifyCa if local => Ok("verify-ca"),
        _ => Err(Error::Forbidden),
    }
}

fn conninfo_value(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_service_routing_is_overridden_by_observed_tcp_target() {
        let options = PgConnectOptions::new()
            .host("restore.test")
            .port(5432)
            .ssl_mode(PgSslMode::VerifyFull);
        let target = restore_target(
            &options,
            (Some("192.0.2.10".into()), Some(5544)),
            "recovery",
            "checklist_restore_fixture",
        )
        .unwrap();
        assert_eq!(
            target,
            "service=checklist-restore host='restore.test' hostaddr='192.0.2.10' port=5544 user='recovery' dbname='checklist_restore_fixture' options='' sslmode=verify-full"
        );
    }

    #[test]
    fn restore_socket_explicitly_clears_service_hostaddr() {
        let options = PgConnectOptions::new()
            .socket("/private/restore")
            .port(5544);
        let target = restore_target(&options, (None, None), "recovery", "fresh").unwrap();
        assert!(target.contains("host='/private/restore' hostaddr='' port=5544"));
    }

    #[test]
    fn restore_unproved_endpoints_are_refused() {
        let options = PgConnectOptions::new();
        for endpoint in [
            (None, None),
            (Some("restore.test".into()), Some(5432)),
            (Some("192.0.2.10".into()), None),
            (Some("192.0.2.10".into()), Some(0)),
            (None, Some(5432)),
        ] {
            assert!(restore_target(&options, endpoint, "recovery", "fresh").is_err());
        }
    }

    #[test]
    fn restore_selector_values_are_quoted() {
        assert_eq!(conninfo_value("role' \\"), "'role\\' \\\\'");
    }

    #[test]
    fn restore_remote_target_requires_verified_tls() {
        for mode in [
            PgSslMode::Disable,
            PgSslMode::Allow,
            PgSslMode::Prefer,
            PgSslMode::Require,
            PgSslMode::VerifyCa,
        ] {
            let options = PgConnectOptions::new().ssl_mode(mode);
            assert!(restore_sslmode(&options, Some("192.0.2.10")).is_err());
            assert!(restore_sslmode(&options, Some("127.0.0.1")).is_ok());
        }
        let options = PgConnectOptions::new().ssl_mode(PgSslMode::VerifyFull);
        assert_eq!(
            restore_sslmode(&options, Some("192.0.2.10")).unwrap(),
            "verify-full"
        );
    }
}
