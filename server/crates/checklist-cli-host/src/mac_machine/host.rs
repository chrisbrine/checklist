use super::read_json;
use checklist_client::commands::{Machine, MachineHost, MachinePlatform};
use std::{
    future::Future,
    io,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{process::Command, sync::Mutex, time::timeout};
use uuid::Uuid;

const NAME_CACHE_TTL: Duration = Duration::from_secs(60);
const FAILURE_CACHE_TTL: Duration = Duration::from_secs(5);

struct CachedHost {
    fetched_at: Instant,
    host: Option<MachineHost>,
}

pub(super) struct HostIdentity {
    computer_id: Option<Uuid>,
    cached: Mutex<Option<CachedHost>>,
}

impl HostIdentity {
    pub(super) fn load() -> io::Result<Self> {
        let computer_id = match read_json::<Uuid>("computer-id.json") {
            Ok(id) if !id.is_nil() => Some(id),
            Ok(_) => return Err(io::Error::other("invalid Mac computer identity")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Ok(Self {
            computer_id,
            cached: Mutex::new(None),
        })
    }
    pub(super) async fn configure(&self, machine: &mut Machine) -> io::Result<()> {
        machine
            .set_host(self.report().await.as_ref())
            .map_err(io::Error::other)
    }
    pub(super) async fn report(&self) -> Option<MachineHost> {
        self.report_with(NAME_CACHE_TTL, FAILURE_CACHE_TTL, fetch_computer_name)
            .await
    }
    async fn report_with<F: FnOnce() -> Fut, Fut: Future<Output = Option<Vec<u8>>>>(
        &self,
        ok_ttl: Duration,
        miss_ttl: Duration,
        fetch: F,
    ) -> Option<MachineHost> {
        let computer_id = self.computer_id?;
        let mut guard = self.cached.lock().await;
        if let Some(entry) = guard.as_ref()
            && entry.fetched_at.elapsed()
                < if entry.host.is_some() {
                    ok_ttl
                } else {
                    miss_ttl
                }
        {
            return entry.host.clone();
        }
        let host = fetch()
            .await
            .and_then(|bytes| display_host(computer_id, &bytes));
        *guard = Some(CachedHost {
            fetched_at: Instant::now(),
            host: host.clone(),
        });
        host
    }
}

async fn fetch_computer_name() -> Option<Vec<u8>> {
    let mut cmd = Command::new("/usr/sbin/scutil");
    cmd.args(["--get", "ComputerName"])
        .env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = timeout(Duration::from_secs(2), cmd.output())
        .await
        .ok()?
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn display_host(computer_id: Uuid, output: &[u8]) -> Option<MachineHost> {
    let name = std::str::from_utf8(output).ok()?.strip_suffix('\n')?;
    let host = MachineHost {
        computer_id,
        name: name.to_owned(),
        platform: MachinePlatform::Macos,
    };
    host.validate().ok()?;
    Some(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn mac_host_reports_the_provisioned_id_and_exact_computer_name() {
        let id = Uuid::from_u128(1);
        let host = display_host(id, "Adama Studio — Test\n".as_bytes()).unwrap();
        assert_eq!(
            (host.computer_id, host.name.as_str(), host.platform.as_str()),
            (id, "Adama Studio — Test", "macos")
        );
    }

    #[test]
    fn mac_host_omits_an_invalid_name_or_identity() {
        let id = Uuid::from_u128(1);
        for output in [b"\n".as_slice(), b" \n", b"a\x00b\n", b"a\nb\n", b"\xff\n"] {
            assert!(display_host(id, output).is_none());
        }
        assert!(display_host(Uuid::nil(), b"Adama\n").is_none());
    }

    #[tokio::test]
    async fn mac_host_caches_computer_name_until_ttl_expires() {
        let identity = HostIdentity {
            computer_id: Some(Uuid::from_u128(7)),
            cached: Mutex::new(None),
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let fetch = |name: &'static str| {
            let calls = Arc::clone(&calls);
            move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Some(format!("{name}\n").into_bytes())
            }
        };
        let ttl = Duration::from_millis(60);
        assert_eq!(
            identity
                .report_with(ttl, ttl, fetch("Adama"))
                .await
                .unwrap()
                .name,
            "Adama"
        );
        assert_eq!(
            identity
                .report_with(ttl, ttl, fetch("Other"))
                .await
                .unwrap()
                .name,
            "Adama"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        tokio::time::sleep(ttl + Duration::from_millis(15)).await;
        assert_eq!(
            identity
                .report_with(ttl, ttl, fetch("Adama Renamed"))
                .await
                .unwrap()
                .name,
            "Adama Renamed"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
