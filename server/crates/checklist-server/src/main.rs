mod config;

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use checklist_api::health::Health;
use checklist_objects::s3;
use checklist_store::postgres;
use config::Config;
use std::{error::Error, time::Duration};
use tokio::{net::TcpListener, signal, time::timeout};
use tracing_subscriber::EnvFilter;

#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone)]
struct Dependencies {
    postgres: postgres::Pool,
    objects: s3::Bucket,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .json()
        .init();

    let config = Config::from_env()?;
    let dependencies = Dependencies {
        postgres: postgres::connect_lazy(&config.database_url)?,
        objects: s3::connect(
            &config.s3_endpoint,
            &config.s3_region,
            &config.s3_bucket,
            &config.s3_access_key,
            &config.s3_secret_key,
        )?,
    };
    let listener = TcpListener::bind(config.listen_addr).await?;
    let shutdown = shutdown_signal()?;
    let router = Router::new()
        .route("/healthz", get(health))
        .route("/readyz", get(readiness))
        .with_state(dependencies);

    tracing::info!(address = %listener.local_addr()?, "server listening");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await?;
    tracing::info!("server stopped");
    Ok(())
}

async fn health() -> Json<Health> {
    Json(Health::Ok)
}

async fn readiness(State(dependencies): State<Dependencies>) -> (StatusCode, Json<Health>) {
    // Isolate the S3 client's request and signing code from the HTTP handler.
    let objects =
        tokio::spawn(async move { timeout(PROBE_TIMEOUT, s3::check(&dependencies.objects)).await });
    let (postgres, objects) = tokio::join!(
        timeout(PROBE_TIMEOUT, postgres::check(&dependencies.postgres)),
        objects,
    );

    let result = match (
        matches!(postgres, Ok(Ok(()))),
        matches!(objects, Ok(Ok(Ok(())))),
    ) {
        (true, true) => Health::Ok,
        (false, true) => Health::Unavailable {
            reason: "postgres_unavailable",
        },
        (true, false) => Health::Unavailable {
            reason: "object_store_unavailable",
        },
        (false, false) => Health::Unavailable {
            reason: "postgres_and_object_store_unavailable",
        },
    };
    let code = if result.is_ok() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (code, Json(result))
}

fn shutdown_signal() -> std::io::Result<impl Future<Output = ()>> {
    #[cfg(unix)]
    let mut terminate = signal::unix::signal(signal::unix::SignalKind::terminate())?;

    Ok(async move {
        #[cfg(unix)]
        tokio::select! {
            _ = terminate.recv() => tracing::info!(signal = "SIGTERM", "shutting down"),
            result = signal::ctrl_c() => log_interrupt(result),
        }
        #[cfg(not(unix))]
        log_interrupt(signal::ctrl_c().await);
    })
}

fn log_interrupt(result: std::io::Result<()>) {
    match result {
        Ok(()) => tracing::info!(signal = "SIGINT", "shutting down"),
        Err(error) => tracing::error!(%error, "could not listen for SIGINT"),
    }
}
