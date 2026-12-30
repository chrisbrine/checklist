mod approval;
mod assets;
mod auth;
mod events;
mod ipc;
mod journal;
mod objects;
mod platform;
mod runtime;
mod smoke;
mod state;
mod transient;
mod updater;
mod window;

use anyhow::{Context, Result, ensure};
use auth::{Pair, Session};
use checklist_desktop_core::{DesktopScope, OwnerKeyStore, SurfaceKind, UpdateStream};
use clap::Parser;
use platform::{key_store::Keys, private::Directory};
use std::{path::PathBuf, sync::Arc};
use uuid::Uuid;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    bundle: PathBuf,
    #[arg(long)]
    bundle_sha256: String,
    #[arg(long)]
    server: Option<String>,
    #[arg(long)]
    stream: Option<String>,
    #[arg(long, requires = "confirm_server")]
    approval_id: Option<Uuid>,
    #[arg(long, requires = "approval_id")]
    confirm_server: Option<Uuid>,
    #[arg(long)]
    fingerprint: bool,
    #[arg(long,alias="headless-check",conflicts_with_all=["approval_id","fingerprint"])]
    smoke_test: bool,
    #[arg(long, requires = "smoke_test")]
    smoke_output: Option<PathBuf>,
    #[arg(long, requires = "smoke_test", conflicts_with = "server")]
    fixture_ca: Option<PathBuf>,
    #[arg(long,conflicts_with_all=["retry","fingerprint","smoke_test","approval_id"])]
    pending: bool,
    #[arg(long,conflicts_with_all=["fingerprint","smoke_test","approval_id"])]
    retry: Option<Uuid>,
}

fn pairing(args: &Args) -> Result<Option<Pair>> {
    use std::io::{IsTerminal, Read};
    let Some(approval) = args.approval_id else {
        return Ok(None);
    };
    ensure!(
        !std::io::stdin().is_terminal(),
        "supply pairing code through a private pipe"
    );
    let mut input = zeroize::Zeroizing::new(String::new());
    std::io::stdin().take(128).read_to_string(&mut input)?;
    Ok(Some(Pair {
        approval,
        server_id: args.confirm_server.context("confirm server identity")?,
        code: input.trim().to_string().into(),
    }))
}

fn main() -> Result<()> {
    if updater::helper_mode()? {
        return Ok(());
    }
    #[cfg(checklist_mac_bundle)]
    let args = auth::mac::args()?;
    #[cfg(not(checklist_mac_bundle))]
    let args = Args::parse();
    start(args)
}

fn start(mut args: Args) -> Result<()> {
    if !args.smoke_test && !updater::start(&mut args.bundle, &mut args.bundle_sha256)? {
        return Ok(());
    }
    open_workspace(args)
}

fn open_workspace(args: Args) -> Result<()> {
    let assets = assets::Assets::load(&args.bundle, Some(&args.bundle_sha256))?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(4)
        .build()?;
    let _guard = rt.enter();
    let (origin, roots, pair, probe) = rt.block_on(launch(&args))?;
    let Some((mut session, profile)) = prepare(&args, origin, roots)? else {
        return Ok(());
    };
    let pair = if args.fixture_ca.is_some() {
        Some(rt.block_on(approval::approval(&session))?)
    } else {
        pair
    };
    rt.block_on(session.connect(pair))
        .context("owner authentication failed")?;
    let scope = rt.block_on(workspace(&session))?;
    if args.pending || args.retry.is_some() {
        return rt.block_on(journal::recover(&session, &scope, args.retry));
    }
    window::run(session, scope, assets, profile, probe, args.bundle)
}

async fn launch(
    args: &Args,
) -> Result<(
    Option<String>,
    Option<String>,
    Option<Pair>,
    Option<window::Probe>,
)> {
    Ok(if let Some(ca) = &args.fixture_ca {
        let probe = window::Probe {
            verified: None,
            output: args.smoke_output.clone(),
        };
        (
            Some(approval::SERVICE.to_owned()),
            Some(std::fs::read_to_string(ca)?),
            None,
            Some(probe),
        )
    } else if args.smoke_test {
        let fixture = smoke::launch(args.server.as_deref()).await?;
        let probe = window::Probe {
            verified: Some(fixture.verified),
            output: args.smoke_output.clone(),
        };
        (
            Some(fixture.origin),
            Some(fixture.roots),
            Some(fixture.pair),
            Some(probe),
        )
    } else {
        let pair = pairing(args)?;
        (args.server.clone(), None, pair, None)
    })
}

async fn workspace(session: &Session) -> Result<DesktopScope> {
    let (projects, _) = runtime::snapshot(session).await?;
    let scope = DesktopScope::new(
        SurfaceKind::Workspace {
            surface: "workspace".into(),
        },
        projects,
    )?;
    Ok(scope)
}

fn prepare(
    args: &Args,
    origin: Option<String>,
    roots: Option<String>,
) -> Result<Option<(Session, PathBuf)>> {
    let profile = state::profile(args.smoke_test)?;
    // The signed app never shares private state with the standalone shell.
    #[cfg(checklist_mac_bundle)]
    let profile = profile.join("org.checklist.app");
    let dir = Arc::new(Directory::open(profile.clone())?);
    let lock = dir.lock().context("desktop profile already in use")?;
    let stream = args
        .stream
        .as_deref()
        .map(UpdateStream::parse)
        .transpose()?;
    let config = state::configure(&dir, origin.as_deref(), stream)?;
    let (keys, cipher) = Keys::open(dir.clone(), config.origin(), args.smoke_test)?;
    let state = Arc::new(state::State::new(dir, config, cipher, lock)?);
    if args.fingerprint {
        println!("{}", keys.public_key_fingerprint()?);
        return Ok(None);
    }
    Ok(Some((Session::new(state, Arc::new(keys), roots)?, profile)))
}

#[cfg(test)]
mod tests;
