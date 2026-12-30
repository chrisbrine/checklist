mod approval;
mod assets;
mod auth;
mod capabilities;
mod drafts;
mod events;
mod ipc;
mod journal;
mod media;
mod objects;
mod platform;
mod recovery;
mod runtime;
mod settings;
mod smoke;
mod startup;
mod state;
mod transient;
mod updater;
mod window;
mod workspace;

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

#[cfg(checklist_mac_bundle)]
impl Args {
    fn isolated_key(&self) -> bool {
        self.smoke_test && self.fixture_ca.is_none()
    }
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

fn desktop_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(4)
        .build()
}

fn open_workspace(args: Args) -> Result<()> {
    let assets = assets::Assets::load(&args.bundle, Some(&args.bundle_sha256))?;
    let rt = desktop_runtime()?;
    let _guard = rt.enter();
    let (origin, roots, pair, probe) = rt.block_on(launch(&args))?;
    let mut startup = window::Startup::default();
    let opened = startup::connect(&rt, &args, origin, roots, pair, &mut startup)?;
    let Some((session, profile, scope)) = opened else {
        return Ok(());
    };
    let verify = args.fixture_ca.is_some().then(|| session.transport.clone());
    if args.pending || args.retry.is_some() {
        return rt.block_on(journal::recover(&session, &scope, args.retry));
    }
    window::run(
        session,
        scope,
        assets,
        profile,
        probe,
        (args.bundle, startup),
    )?;
    if let Some(transport) = verify {
        return rt.block_on(settings::alerts::verify(&transport));
    }
    Ok(())
}

async fn authenticate(args: &Args, session: &mut Session, pair: Option<Pair>) -> Result<()> {
    let pair = if args.fixture_ca.is_some() {
        Some(approval::approval(session).await?)
    } else {
        pair
    };
    session
        .connect(pair)
        .await
        .context("owner authentication failed")?;
    #[cfg(checklist_mac_bundle)]
    if !args.smoke_test || args.fixture_ca.is_some() {
        auth::mac::migrate(&session.state, args.fixture_ca.is_some())?;
        if args.fixture_ca.is_some() {
            session
                .connect(None)
                .await
                .context("paired refresh failed")?;
            session
                .transport
                .key_store()
                .clear_refresh_credentials(approval::SERVICE)?;
            session
                .connect(None)
                .await
                .context("owner recovery failed")?;
            println!("Isolated Secure Enclave pairing, refresh and owner recovery passed");
        }
    }
    Ok(())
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

fn configure(
    dir: &Directory,
    origin: Option<&str>,
    args: &Args,
) -> Result<checklist_desktop_core::AppConfig> {
    let stream = args
        .stream
        .as_deref()
        .map(UpdateStream::parse)
        .transpose()?;
    state::configure(dir, origin, stream)
}

fn prepare(
    args: &Args,
    origin: Option<String>,
    roots: Option<String>,
) -> Result<Option<(Session, PathBuf)>> {
    let (dir, profile, lock) = startup::directory(args)?;
    let config = configure(&dir, origin.as_deref(), args)?;
    #[cfg(checklist_mac_bundle)]
    let (keys, cipher, provisioning) =
        Keys::launch(dir.clone(), config.origin(), args.isolated_key())?;
    #[cfg(not(checklist_mac_bundle))]
    let (keys, cipher) = Keys::open(dir.clone(), config.origin(), args.smoke_test)?;
    let state = Arc::new(state::State::new(dir, config, cipher, lock)?);
    if args.fingerprint {
        println!("{}", keys.public_key_fingerprint()?);
        return Ok(None);
    }
    let session = Session::new(state, Arc::new(keys), roots)?;
    #[cfg(checklist_mac_bundle)]
    let session = {
        let mut session = session;
        session.provisioning = provisioning;
        session
    };
    Ok(Some((session, profile)))
}

#[cfg(test)]
mod tests;
