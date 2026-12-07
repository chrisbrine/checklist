use super::read_json;
use checklist_client::commands::{Machine, MachineHost, MachinePlatform};
use std::{io, process::Stdio, time::Duration};
use tokio::{process::Command, time::timeout};
use uuid::Uuid;

pub(super) struct HostIdentity(Option<Uuid>);

impl HostIdentity {
    pub(super) fn load() -> io::Result<Self> {
        match read_json::<Uuid>("computer-id.json") {
            Ok(id) if !id.is_nil() => Ok(Self(Some(id))),
            Ok(_) => Err(io::Error::other("invalid Mac computer identity")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self(None)),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn configure(&self, machine: &mut Machine) -> io::Result<()> {
        machine
            .set_host(self.report().await.as_ref())
            .map_err(io::Error::other)
    }

    pub(super) async fn report(&self) -> Option<MachineHost> {
        let computer_id = self.0?;
        let mut command = Command::new("/usr/sbin/scutil");
        command
            .args(["--get", "ComputerName"])
            .env_clear()
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let output = timeout(Duration::from_secs(2), command.output())
            .await
            .ok()?
            .ok()?;
        if !output.status.success() {
            return None;
        }
        display_host(computer_id, &output.stdout)
    }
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

    #[test]
    fn mac_host_reports_the_provisioned_id_and_exact_computer_name() {
        let computer_id = Uuid::from_u128(1);
        let host = display_host(computer_id, "Adama Studio — Test\n".as_bytes()).unwrap();
        assert_eq!(host.computer_id, computer_id);
        assert_eq!(host.name, "Adama Studio — Test");
        assert_eq!(host.platform.as_str(), "macos");
    }

    #[test]
    fn mac_host_omits_an_invalid_name_or_identity() {
        let computer_id = Uuid::from_u128(1);
        for output in [b"\n".as_slice(), b" \n", b"a\x00b\n", b"a\nb\n", b"\xff\n"] {
            assert!(display_host(computer_id, output).is_none());
        }
        assert!(display_host(Uuid::nil(), b"Adama\n").is_none());
    }
}
