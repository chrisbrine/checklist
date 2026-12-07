use super::*;
use crate::mac_supervisor::provider::Provider;
use std::path::PathBuf;
use uuid::Uuid;

struct Peer(Option<SignedProcess>);

impl PeerSource for Peer {
    fn observe(&self, _: &UnixStream) -> io::Result<(SignedProcess, [u32; 8])> {
        self.0
            .clone()
            .map(|process| (process, [0; 8]))
            .ok_or_else(|| io::Error::other("missing fixture peer"))
    }
}

struct Proof(VerifiedLaunch);

impl ProviderLaunchProof for Proof {
    fn verify_launch(&self, _: &ObservedShim) -> io::Result<VerifiedLaunch> {
        Ok(self.0.clone())
    }
}

struct Refuse;

impl ProviderLaunchProof for Refuse {
    fn verify_launch(&self, _: &ObservedShim) -> io::Result<VerifiedLaunch> {
        Err(io::Error::other("missing fixture provider proof"))
    }
}

fn fixture() -> (SignedProcess, Proof) {
    let shim = SignedProcess {
        pid: 1000,
        started: (1, 2),
        uid: 501,
        gid: 20,
        executable: PathBuf::from(CLI_PATH),
        code_hash: [1; 20],
    };
    let process = SignedProcess {
        executable: PathBuf::from("/fixture/provider"),
        pid: 999,
        ..shim.clone()
    };
    let proof = Proof(VerifiedLaunch {
        process,
        provider: Provider::Codex,
        installation: Uuid::from_u128(1),
        conversation: Uuid::from_u128(2),
        workspace: PathBuf::from("/fixture/workspace"),
        app: None,
        worker_pid_version: None,
    });
    (shim, proof)
}

#[tokio::test]
async fn mac_supervisor_missing_wrong_or_root_peer_never_admits() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let (shim, proof) = fixture();
    assert!(Admission::check(&stream, &Peer(None), &proof).is_err());
    for (uid, gid) in [(0, 0), (502, 20), (501, 21), (501, 0)] {
        let wrong = SignedProcess {
            uid,
            gid,
            ..shim.clone()
        };
        assert!(Admission::check(&stream, &Peer(Some(wrong)), &proof).is_err());
    }
    let unprotected = SignedProcess {
        executable: PathBuf::from("/Applications/Checklist.app/Contents/MacOS/checklist"),
        ..shim.clone()
    };
    assert!(Admission::check(&stream, &Peer(Some(unprotected)), &proof).is_err());
    assert!(Admission::check(&stream, &Peer(Some(shim)), &Refuse).is_err());
}

#[tokio::test]
async fn mac_supervisor_rechecks_pid_generation_and_exact_provider() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let (shim, mut proof) = fixture();
    let admission = Admission::check(&stream, &Peer(Some(shim.clone())), &proof).unwrap();
    assert!(
        admission
            .verify(&stream, &Peer(Some(shim.clone())), &proof)
            .is_ok()
    );
    let reused = SignedProcess {
        started: (1, 3),
        ..shim.clone()
    };
    assert!(
        admission
            .verify(&stream, &Peer(Some(reused)), &proof)
            .is_err()
    );
    proof.0.conversation = Uuid::from_u128(3);
    assert!(
        admission
            .verify(&stream, &Peer(Some(shim)), &proof)
            .is_err()
    );
}

#[tokio::test]
async fn mac_supervisor_unavailable_isolation_fences_admission_and_rechecks() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let (shim, proof) = fixture();
    assert!(Admission::check(&stream, &Peer(None), &proof).is_err());
    let source = Peer(Some(shim));
    let admission = Admission::check(&stream, &source, &proof).unwrap();
    assert!(admission.verify(&stream, &Peer(None), &proof).is_err());
    let (substitute, _other) = UnixStream::pair().unwrap();
    assert!(admission.verify(&substitute, &source, &proof).is_err());
}

#[tokio::test]
async fn mac_supervisor_admission_byte_requires_current_isolation() {
    use tokio::io::AsyncReadExt;

    let (channel, mut shim) = UnixStream::pair().unwrap();
    let no_longer_current = || Err(io::Error::other("fixture isolation lost at hand-off"));
    assert!(
        acknowledge_admission(&channel, no_longer_current)
            .await
            .is_err()
    );
    assert_eq!(
        shim.try_read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    acknowledge_admission(&channel, || Ok(())).await.unwrap();
    assert_eq!(shim.read_u8().await.unwrap(), ADMITTED);
}

#[tokio::test]
async fn mac_supervisor_changed_signature_installation_and_workspace_fail_rechecks() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let (shim, proof) = fixture();
    let source = Peer(Some(shim));
    let admission = Admission::check(&stream, &source, &proof).unwrap();
    let mut changed = proof.0.clone();
    changed.process.code_hash = [2; 20];
    assert!(admission.verify(&stream, &source, &Proof(changed)).is_err());
    let mut changed = proof.0.clone();
    changed.installation = Uuid::from_u128(3);
    assert!(admission.verify(&stream, &source, &Proof(changed)).is_err());
    let mut changed = proof.0.clone();
    changed.workspace = PathBuf::from("/fixture/replaced");
    assert!(admission.verify(&stream, &source, &Proof(changed)).is_err());
    assert!(admission.verify(&stream, &source, &Refuse).is_err());
}
