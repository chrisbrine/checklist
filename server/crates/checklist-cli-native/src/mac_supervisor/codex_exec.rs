use super::{
    launch,
    provision::{DIRECTORY, Store},
};
use checklist_cli_host::shim::supervised::{CLI_PATH, bind_supervisor, protected_path};
use checklist_cli_native_codex::mac_exec;
use checklist_client::commands::Digest;
use ring::digest::{Context, SHA256};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    time::Duration,
};
use tokio::time::timeout;

const STARTUP: Duration = Duration::from_secs(35);
const RUN: Duration = Duration::from_secs(180);
// OpenAI-signed darwin-arm64 build of Codex 0.173.0. New builds require
// review of the native thread event and MCP metadata as well as a new pin.
const ARM64_SHA256: &str = "c1b28ffe0db1902e6b4e0c8c7df8c028cd0f4509e248ed13e0008bd3923df6f2";

pub(super) async fn run(store: Store) -> io::Result<()> {
    let config = store.codex_exec()?;
    let account = mac_exec::Account {
        uid: config.uid,
        gid: config.gid,
        workspace: config.workspace.clone(),
    };
    let prompt = mac_exec::read_prompt()?;
    let binary = Path::new(DIRECTORY).join("codex");
    verify_binary(&binary)?;
    let (_socket, listener) = bind_supervisor()?;
    let (launch, running) = timeout(
        STARTUP,
        mac_exec::start(&account, &binary, CLI_PATH, store.origin(), &prompt),
    )
    .await??;
    let (channel, _) = timeout(STARTUP, listener.accept()).await??;
    let serving = launch::serve_codex_exec(channel, &store, &launch::Kernel, &launch, &config);
    let (status, ()) = timeout(RUN, async { tokio::try_join!(running.wait(), serving) }).await??;
    if !status.success() {
        return Err(refused());
    }
    println!("{}", launch.thread);
    Ok(())
}

fn verify_binary(binary: &Path) -> io::Result<()> {
    protected_path(binary, false)?;
    let mut file = File::open(binary)?;
    let mut hash = Context::new(&SHA256);
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    let expected: Digest =
        serde_json::from_value(serde_json::json!(ARM64_SHA256)).map_err(io::Error::other)?;
    (cfg!(target_arch = "aarch64") && hash.finish().as_ref() == expected.as_bytes())
        .then_some(())
        .ok_or_else(refused)
}

fn refused() -> io::Error {
    io::Error::other("Mac Codex exec launch or native thread could not be verified")
}
