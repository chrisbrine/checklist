use super::{DIRECTORY, MacStore, Saved, persist, read_json, write_private};
use crate::shim::supervised::{app_signer_peer, log_event};
use checklist_client::commands::{
    Error as ClientError, Machine,
    mcp::channel::{read_frame, write_frame},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, chown},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::BufReader,
    net::{UnixListener, UnixStream},
    time::timeout,
};
use uuid::Uuid;

const PENDING: &str = "pairing-pending.json";
const INPUT_LIMIT: Duration = Duration::from_secs(5);
const PAIR_LIMIT: Duration = Duration::from_secs(25);
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

impl MacStore {
    pub async fn await_pairing(&self) -> io::Result<()> {
        if self.paired()? {
            return Ok(());
        }
        let account = self.current_config()?.pairing_account()?;
        let (_path, listener) = PairSocket::bind(Path::new(DIRECTORY), account)?;
        log_event("pairing", &"waiting for the signed app");
        while !self.accept_pairing(&listener, account).await? {}
        Ok(())
    }

    async fn accept_pairing(
        &self,
        listener: &UnixListener,
        account: (u32, u32),
    ) -> io::Result<bool> {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                // A failed accept is transient: keep the socket and wait again.
                log_event("pairing accept failed", &error);
                tokio::time::sleep(ACCEPT_PAUSE).await;
                return Ok(false);
            }
        };
        let paired = match receive(stream, account).await {
            Ok(approval) => self.finish_pairing(approval).await,
            Err(error) => {
                log_event("pairing refused", &error);
                return Ok(false);
            }
        };
        match &paired {
            Ok(true) => log_event("pairing", &"paired"),
            Ok(false) => log_event("pairing refused", &"the server did not accept the approval"),
            Err(error) => log_event("pairing stopped", error),
        }
        paired
    }

    pub async fn pair(&self) -> io::Result<()> {
        if self.paired()? {
            return Err(io::Error::other("Mac machine is already paired"));
        }
        let account = self.current_config()?.pairing_account()?;
        if self
            .finish_pairing(receive(inherited_admin()?, account).await?)
            .await?
        {
            Ok(())
        } else {
            Err(io::Error::other("Mac pairing approval was refused"))
        }
    }

    fn paired(&self) -> io::Result<bool> {
        pairing_status(
            read_json::<Saved>("credentials.json"),
            read_json::<Attempt>(PENDING),
            self.origin(),
        )
    }

    async fn finish_pairing(&self, mut incoming: PeerApproval) -> io::Result<bool> {
        let paired = self.install_credentials(&incoming).await?;
        // A lost acknowledgment cannot undo persisted pairing or block admission.
        let _ = timeout(
            INPUT_LIMIT,
            write_frame(&mut incoming.stream, &json!({"paired":paired})),
        )
        .await;
        Ok(paired)
    }

    async fn install_credentials(&self, incoming: &PeerApproval) -> io::Result<bool> {
        let approval = &incoming.approval;
        let mut finish = None;
        let approval_id = approval.approval_id.to_string();
        let request = Machine::pair_fenced(
            self.server()?,
            self.config.installation,
            self.attestor()?,
            &approval_id,
            &approval.code,
            |command_id| {
                incoming.fence(command_id)?;
                finish = Some(command_id);
                Ok(())
            },
        );
        let result = timeout(PAIR_LIMIT, request).await;
        match result {
            Ok(Ok(machine)) => {
                persist(&Saved::new(self.origin(), &machine)?)?;
                Ok(true)
            }
            Ok(Err(ClientError::Http(status))) if matches!(status.as_u16(), 400 | 401 | 403) => {
                finish
                    .map(|command_id| Attempt::Refused {
                        approval_id: approval.approval_id,
                        command_id,
                    })
                    .as_ref()
                    .map(save_attempt)
                    .transpose()?;
                Ok(false)
            }
            _ if finish.is_none() => Ok(false),
            _ => Err(reconcile()),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Attempt {
    Pending { approval_id: Uuid, command_id: Uuid },
    Refused { approval_id: Uuid, command_id: Uuid },
}

fn save_attempt(attempt: &Attempt) -> io::Result<()> {
    write_private(PENDING, &serde_json::to_vec(attempt)?)
}

fn pairing_status(
    credentials: io::Result<Saved>,
    pending: io::Result<Attempt>,
    origin: &str,
) -> io::Result<bool> {
    match credentials {
        Ok(saved) if saved.origin == origin && saved.credentials.is_some() => return Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(reconcile()),
    }
    match pending {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Ok(Attempt::Refused { .. }) => Ok(false),
        _ => Err(reconcile()),
    }
}

fn reconcile() -> io::Error {
    io::Error::other("Mac pairing requires reconciliation of the original approval")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    approval_id: Uuid,
    code: String,
}

impl Approval {
    fn parse(frame: &[u8]) -> io::Result<Self> {
        let parsed: Self = serde_json::from_slice(frame)
            .map_err(|_| io::Error::other("invalid Mac pairing approval"))?;
        let well_formed = !parsed.approval_id.is_nil()
            && parsed.code.len() == 43
            && parsed
                .code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte));
        well_formed
            .then_some(parsed)
            .ok_or_else(|| io::Error::other("invalid Mac pairing approval"))
    }
}

struct PeerApproval {
    stream: UnixStream,
    approval: Approval,
    token: [u32; 8],
    account: (u32, u32),
}

impl PeerApproval {
    fn fence(&self, command_id: Uuid) -> Result<(), ClientError> {
        if app_signer_peer(&self.stream, self.account).ok() != Some(self.token) {
            return Err(ClientError::Invalid(
                "Mac pairing signer changed before finish",
            ));
        }
        save_attempt(&Attempt::Pending {
            approval_id: self.approval.approval_id,
            command_id,
        })
        .map_err(|_| ClientError::Invalid("Mac pairing fence failed"))
    }
}

async fn receive(stream: UnixStream, account: (u32, u32)) -> io::Result<PeerApproval> {
    let peer = app_signer_peer(&stream, account)?;
    let mut reader = BufReader::new(stream);
    let bytes = timeout(INPUT_LIMIT, read_frame(&mut reader, 1024))
        .await??
        .ok_or_else(|| io::Error::other("Mac pairing approval missing"))?;
    let approval = Approval::parse(&bytes)?;
    if !reader.buffer().is_empty() || app_signer_peer(reader.get_ref(), account)? != peer {
        return Err(io::Error::other("Mac pairing peer or framing changed"));
    }
    Ok(PeerApproval {
        stream: reader.into_inner(),
        approval,
        token: peer,
        account,
    })
}

struct PairSocket(PathBuf);

impl PairSocket {
    fn bind(root: &Path, (uid, gid): (u32, u32)) -> io::Result<(Self, UnixListener)> {
        let path = root.join("pairing.sock");
        match fs::symlink_metadata(&path) {
            Ok(info) if info.file_type().is_socket() && [0, uid].contains(&info.uid()) => {
                fs::remove_file(&path)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(io::Error::other("unexpected Mac pairing socket path")),
        }
        let listener = UnixListener::bind(&path)?;
        let owned = Self(path);
        fs::set_permissions(&owned.0, fs::Permissions::from_mode(0o600))?;
        chown(&owned.0, Some(uid), Some(gid))?;
        Ok((owned, listener))
    }
}

impl Drop for PairSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn inherited_admin() -> io::Result<UnixStream> {
    // SAFETY: The syscall copies standard input onto a new CLOEXEC descriptor.
    let fd = unsafe { libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    crate::inherited_stream(fd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_pairing_rejects_unknown_fields_nil_ids_and_invalid_codes() {
        let input = json!({"approval_id":Uuid::new_v4(),"code":"a".repeat(43)});
        assert!(Approval::parse(&serde_json::to_vec(&input).unwrap()).is_ok());
        for (key, value) in [
            ("approval_id", json!(Uuid::nil())),
            ("code", json!("a".repeat(42))),
            ("extra", json!(true)),
        ] {
            let mut invalid = input.clone();
            invalid[key] = value;
            assert!(Approval::parse(&serde_json::to_vec(&invalid).unwrap()).is_err());
        }
    }

    #[test]
    fn mac_pairing_fences_an_uncertain_exchange_and_recovers_a_persisted_pair() {
        let missing = || io::Error::from(io::ErrorKind::NotFound);
        let origin = "https://checklist.example";
        assert!(!pairing_status(Err(missing()), Err(missing()), origin).unwrap());
        let (approval_id, command_id) = (Uuid::new_v4(), Uuid::new_v4());
        let pending = || {
            Ok(Attempt::Pending {
                approval_id,
                command_id,
            })
        };
        let refused = Ok(Attempt::Refused {
            approval_id,
            command_id,
        });
        assert!(!pairing_status(Err(missing()), refused, origin).unwrap());
        assert!(pairing_status(Err(missing()), pending(), origin).is_err());
        let saved = Saved {
            origin: origin.into(),
            expires_at: 0,
            credentials: Some(json!({})),
        };
        assert!(pairing_status(Ok(saved), pending(), origin).unwrap());
    }
}
