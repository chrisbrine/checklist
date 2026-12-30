use super::dependencies::{DatabaseReadiness, database_readiness, object_readiness};
use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use checklist_api::health::Health;
use checklist_api_registry::{
    metrics::server_metrics,
    profiling::{self, ProfilingControl},
};
use checklist_domain::metrics::PROMETHEUS_CONTENT_TYPE;
use checklist_integration_edge::metrics::write_integration_work_metrics;
use object_store::aws::AmazonS3;
use sqlx::PgPool;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Semaphore, time::timeout};
#[cfg(test)]
#[path = "health_tests.rs"]
mod tests;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
#[derive(Clone)]
pub(super) struct Probes {
    postgres: PgPool,
    objects: Arc<AmazonS3>,
    readiness: Arc<Semaphore>,
    starting: Arc<AtomicBool>,
    quiescing: Arc<AtomicBool>,
    metrics: Arc<Metrics>,
    store: Option<Arc<checklist_store_runtime::Store>>,
    profiling: ProfilingControl,
}
#[derive(Default)]
struct Metrics {
    live_ok: AtomicU64,
    ready_ok: AtomicU64,
    ready_unavailable: AtomicU64,
}
impl Probes {
    pub(super) fn new(postgres: PgPool, objects: AmazonS3, starting: bool) -> Self {
        Self {
            postgres,
            objects: Arc::new(objects),
            readiness: Arc::new(Semaphore::new(1)),
            starting: Arc::new(AtomicBool::new(starting)),
            quiescing: Arc::new(AtomicBool::new(false)),
            metrics: Arc::new(Metrics::default()),
            store: None,
            profiling: ProfilingControl::default(),
        }
    }
    pub(super) fn attach_store(&mut self, store: Arc<checklist_store_runtime::Store>) {
        self.store = Some(store);
    }
    pub(super) fn attach_profiling(&mut self, profiling: ProfilingControl) {
        self.profiling = profiling;
    }
    pub(super) fn start_quiescing(&self) {
        self.quiescing.store(true, Ordering::Release);
    }
    pub(super) fn finish_starting(&self) {
        self.starting.store(false, Ordering::Release);
    }
    pub(super) fn client_routes(&self) -> Router {
        Router::new()
            .route("/health/live", get(liveness).head(unsupported))
            .route("/healthz", get(liveness).head(unsupported))
            .with_state(self.clone())
    }
    pub(super) fn operator_routes(&self) -> Router {
        Router::new()
            .route("/health/ready", get(readiness).head(unsupported))
            .route("/readyz", get(readiness).head(unsupported))
            .route("/metrics", get(metrics).head(unsupported))
            .with_state(self.clone())
            .merge(profiling::routes(self.profiling.clone()))
    }
    async fn check_readiness(&self) -> Health {
        if self.quiescing.load(Ordering::Acquire) {
            return Health::Unavailable {
                reason: "quiescing",
            };
        }
        if self.starting.load(Ordering::Acquire) {
            return Health::Unavailable {
                reason: "startup_migration_pending",
            };
        }
        let Ok(permit) = self.readiness.clone().try_acquire_owned() else {
            return Health::Unavailable {
                reason: "readiness_probe_busy",
            };
        };
        let probes = self.clone();
        // Keep the slot until both bounded probes finish, including after an
        // operator disconnect. Isolate legacy dependency panics from HTTP.
        let results = tokio::spawn(async move {
            let _permit = permit;
            tokio::join!(
                timeout(PROBE_TIMEOUT, async {
                    if let Some(store) = &probes.store
                        && store.public_authority_epoch().await.is_err()
                    {
                        return DatabaseReadiness::Unavailable;
                    }
                    database_readiness(&probes.postgres).await
                }),
                timeout(PROBE_TIMEOUT, object_readiness(&probes.objects)),
            )
        })
        .await;
        if self.quiescing.load(Ordering::Acquire) {
            return Health::Unavailable {
                reason: "quiescing",
            };
        }
        use DatabaseReadiness::{ReadOnly, Schema, Unavailable, Writable};
        let (db, s3) = results.map_or((Unavailable, false), |(db, s3)| {
            (db.unwrap_or(Unavailable), s3.unwrap_or(false))
        });
        match (db, s3) {
            (Writable, true) => Health::Ok,
            (Schema, _) => Health::Unavailable {
                reason: "postgres_schema_not_current",
            },
            (ReadOnly, _) => Health::Unavailable {
                reason: "postgres_read_only",
            },
            (Unavailable, true) => Health::Unavailable {
                reason: "postgres_unavailable",
            },
            (Writable, false) => Health::Unavailable {
                reason: "object_store_unavailable",
            },
            (Unavailable, false) => Health::Unavailable {
                reason: "postgres_and_object_store_unavailable",
            },
        }
    }
}
async fn unsupported() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}
async fn liveness(State(probes): State<Probes>) -> impl IntoResponse {
    probes.metrics.live_ok.fetch_add(1, Ordering::Relaxed);
    ([(header::CACHE_CONTROL, "no-store")], Json(Health::Ok))
}
async fn readiness(State(probes): State<Probes>) -> impl IntoResponse {
    let result = probes.check_readiness().await;
    let (status, counter) = if result.is_ok() {
        (StatusCode::OK, &probes.metrics.ready_ok)
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            &probes.metrics.ready_unavailable,
        )
    };
    counter.fetch_add(1, Ordering::Relaxed);
    (status, [(header::CACHE_CONTROL, "no-store")], Json(result))
}
async fn metrics(State(probes): State<Probes>) -> impl IntoResponse {
    let m = &probes.metrics;
    let health = (
        m.live_ok.load(Ordering::Relaxed),
        m.ready_ok.load(Ordering::Relaxed),
        m.ready_unavailable.load(Ordering::Relaxed),
    );
    let mut extra = String::new();
    write_integration_work_metrics(&mut extra);
    let body = server_metrics().render_prometheus(
        health,
        probes.store.as_ref().map(|s| s.pool_begin_metrics()),
        probes.profiling.metrics_snapshot(),
        &extra,
    );
    (
        [
            (header::CONTENT_TYPE, PROMETHEUS_CONTENT_TYPE),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
}
