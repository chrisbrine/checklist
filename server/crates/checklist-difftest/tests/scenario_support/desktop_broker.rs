use checklist_client::commands::mcp::channel::{read_value, write_frame};
use checklist_domain::identity::BrokerBinding;
use checklist_store_core::Identity;
use checklist_store_identity::Credentials;
use checklist_store_native_service::desktop_observations::Target;
use serde_json::{Value, json};
use std::{
    io,
    os::{
        fd::{OwnedFd, RawFd},
        unix::net::UnixStream as StdStream,
    },
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::BufReader,
    net::UnixStream,
    process::{Child, Command},
    time::timeout,
};

const IO_LIMIT: Duration = Duration::from_secs(35);

pub(crate) struct Connection<'a> {
    pub(crate) origin: &'a str,
    pub(crate) ca: &'a str,
    pub(crate) identity: Identity,
}

pub(crate) struct Frames(pub(crate) BufReader<UnixStream>);

impl Frames {
    pub(crate) fn new(stream: StdStream) -> Self {
        stream.set_nonblocking(true).unwrap();
        Self(BufReader::new(UnixStream::from_std(stream).unwrap()))
    }

    pub(crate) async fn send(&mut self, value: &Value) {
        timeout(IO_LIMIT, write_frame(self.0.get_mut(), value))
            .await
            .expect("fixture write deadline")
            .expect("fixture frame write");
    }

    pub(crate) async fn receive(&mut self) -> Value {
        timeout(IO_LIMIT, read_value(&mut self.0))
            .await
            .expect("fixture read deadline")
            .expect("fixture frame read")
    }

    pub(crate) async fn expect_eof(&mut self) {
        let closed = timeout(IO_LIMIT, read_value(&mut self.0))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(closed.kind(), io::ErrorKind::UnexpectedEof);
    }
}

pub(crate) struct Broker {
    pub(crate) control: Frames,
    child: Child,
}

impl Broker {
    pub(crate) async fn spawn(
        service: Connection<'_>,
        credentials: &Credentials,
        pkcs8: &[u8],
        action: Value,
        fds: &[RawFd],
    ) -> Self {
        let (control, child) = StdStream::pair().unwrap();
        let fds = fds.to_vec();
        let mut command = Command::new(binary());
        command
            .env_clear()
            .args(["--server", service.origin, "host"])
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(Stdio::null())
            .kill_on_drop(true);
        // SAFETY: the child only changes the descriptor flags on the supplied
        // owned fixture sockets before exec. It touches no parent state.
        unsafe {
            command.pre_exec(move || {
                const F_SETFD: i32 = 2;
                unsafe extern "C" {
                    fn fcntl(fd: i32, cmd: i32, arg: i32) -> i32;
                }
                for &fd in &fds {
                    if fcntl(fd, F_SETFD, 0) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let child = command
            .spawn()
            .expect("spawn only the disposable host fixture");
        let mut control = Frames::new(control);
        let installation = service.identity;
        control.send(&json!({
            "origin":service.origin, "ca_pem":service.ca,
            "installation":{"server_id":installation.server_id,"incarnation":installation.incarnation},
            "attestor_pkcs8":pkcs8,"enrollment":{"kind":"resume","credentials":credentials},
            "action":action,
        })).await;
        Self { control, child }
    }

    pub(crate) async fn control(&mut self, command: Value) -> Value {
        self.control.send(&command).await;
        self.control.receive().await
    }

    pub(crate) async fn finish(mut self) {
        drop(self.control);
        let status = timeout(IO_LIMIT, self.child.wait()).await.unwrap().unwrap();
        assert!(status.success(), "disposable broker exited with {status}");
    }
}

fn binary() -> PathBuf {
    std::env::var_os("CHECKLIST_5B_SHIM").map_or_else(
        || {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("checklist")
        },
        PathBuf::from,
    )
}

pub(crate) fn registration(target: &Target, binding: &BrokerBinding, host: Value) -> Value {
    json!({"kind":"desktop","registration":{
        "binding":binding,"project_id":target.project_id,"session_id":target.session_id,
        "recipient_generation":target.recipient_generation,"host":host,
    }})
}
