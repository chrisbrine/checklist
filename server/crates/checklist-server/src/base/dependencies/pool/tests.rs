use super::*;
use crate::base::dependencies::{Settings, database_at};
use reqwest::Url;
use sqlx::postgres::PgPoolOptions;
use tokio::time::{sleep, timeout};

#[tokio::test]
async fn main_pools_start_empty_and_keep_their_limits() {
    let mut settings = Settings::default();
    for (key, limit) in [(None, 8), (Some("identity".into()), 28)] {
        settings.identity_key_file = key;
        let url = Url::parse("postgres://127.0.0.1:1/unused").unwrap();
        let pool = database_at(&settings, url).await.unwrap();
        let options = pool.options();
        assert_eq!(pool.size(), 0);
        assert_eq!(options.get_max_connections(), limit);
        assert_eq!(options.get_min_connections(), 0);
        assert_eq!(options.get_acquire_timeout(), Duration::from_secs(5));
        assert_eq!(options.get_idle_timeout(), Some(Duration::from_secs(60)));
        assert!(options.get_test_before_acquire());
        let connect_debug = format!("{:?}", pool.connect_options());
        assert!(
            connect_debug.contains("statement_cache_capacity: 1024"),
            "unexpected connect options: {connect_debug}"
        );
    }
}

#[tokio::test]
async fn secondary_pool_lanes_set_timeouts_idle_eviction_and_statement_cache() {
    let base = PgPoolOptions::new()
        .connect_lazy("postgres://postgres@127.0.0.1:1/unused")
        .unwrap();
    let background =
        crate::base::application::startup::evicting_pool_lane(&base, 9, Duration::from_secs(5));
    assert_eq!(background.options().get_max_connections(), 9);
    assert_eq!(
        background.options().get_acquire_timeout(),
        Duration::from_secs(5)
    );
    assert_eq!(
        background.options().get_idle_timeout(),
        Some(Duration::from_secs(60))
    );
    let hint =
        crate::base::application::startup::evicting_pool_lane(&base, 4, Duration::from_secs(2));
    assert_eq!(hint.options().get_max_connections(), 4);
    assert_eq!(hint.options().get_acquire_timeout(), Duration::from_secs(2));
    assert_eq!(
        hint.options().get_idle_timeout(),
        Some(Duration::from_secs(60))
    );
    let lane = crate::base::application::startup::pool_lane(&base, 2);
    assert_eq!(
        lane.options().get_idle_timeout(),
        Some(Duration::from_secs(60))
    );
    let debug = format!("{:?}", lane.connect_options());
    assert!(
        debug.contains("statement_cache_capacity: 1024"),
        "unexpected lane connect options: {debug}"
    );
}

#[tokio::test]
async fn idle_connections_retire_through_probes_and_the_first_burst_refills() {
    let Ok(url) = std::env::var("CHECKLIST_TEST_DATABASE_URL") else {
        eprintln!("pool test skipped; set CHECKLIST_TEST_DATABASE_URL to disposable PostgreSQL");
        return;
    };
    let options = url.parse::<PgConnectOptions>().unwrap();
    assert_eq!(options.get_host(), "127.0.0.1");
    assert!(options.get_socket().is_none());
    let pool = open(options, 8, Duration::from_secs(1));
    let mut held = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *held)
        .await
        .unwrap();
    burst(&pool).await;
    timeout(Duration::from_secs(5), serial_probes(&pool))
        .await
        .expect("serial probes kept excess connections alive");
    timeout(Duration::from_secs(5), wait_for_reaper(&pool))
        .await
        .expect("SQLx did not reap the remaining idle connections");
    burst(&pool).await;
    let same: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *held)
        .await
        .unwrap();
    assert_eq!(pid, same);
    held.commit().await.unwrap();
    pool.close().await;
}

async fn serial_probes(pool: &PgPool) {
    while pool.size() > 3 {
        sqlx::query("SELECT 1").execute(pool).await.unwrap();
        sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_for_reaper(pool: &PgPool) {
    while pool.size() > 1 {
        sleep(Duration::from_millis(25)).await;
    }
}

async fn burst(pool: &PgPool) {
    let mut connections = Vec::new();
    for _ in 0..7 {
        let mut connection = pool.acquire().await.unwrap();
        sqlx::query("SELECT 1")
            .execute(&mut *connection)
            .await
            .unwrap();
        connections.push(connection);
    }
    assert_eq!(pool.size(), 8);
}
