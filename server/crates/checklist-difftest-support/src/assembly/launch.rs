use super::{
    Assembly,
    http::{ServerProcess, put, report_binary, required_path},
    launch_setup::{
        Database, Ports, TlsMaterial, fixture_dsn, server_command, start_edge, trusted_client,
    },
    transfer_profile,
};
use crate::identity::Fixture;
use checklist_domain::identity::encode_secret;
use reqwest::{Client, StatusCode, Url};
use std::{env, fs, net::SocketAddr, process::Command, time::Duration};
use uuid::Uuid;

impl Assembly {
    pub fn start() -> std::pin::Pin<Box<dyn std::future::Future<Output = Self> + Send>> {
        Box::pin(async { Self::start_with_fixture(Fixture::new().await).await })
    }

    async fn start_with_fixture(db: Fixture) -> Self {
        let binary = required_path("CHECKLIST_3I_SERVER");
        report_binary(&binary);
        let scratch = required_path("CHECKLIST_3I_SCRATCH");
        let garage: SocketAddr = env::var("CHECKLIST_TEST_S3_ADDR")
            .expect("3I requires a disposable Garage fixture")
            .parse()
            .expect("Garage fixture address");
        assert!(garage.ip().is_loopback());
        assert!(scratch.is_dir(), "3I scratch directory must already exist");

        let directory = scratch.join(format!("3i-{}", Uuid::new_v4()));
        fs::create_dir(&directory).expect("create a disposable 3I directory");

        let tls = TlsMaterial::write(&directory);
        let ports = Ports::reserve().await;
        let dsn = fixture_dsn(&db);
        let addresses = ports.addresses();
        let transfer_origin = &addresses.transfer_origin;
        let edge_task = start_edge(&db, &dsn, &tls, ports.edge, garage, transfer_origin).await;
        let mut command = server_command(
            binary,
            &directory,
            &tls,
            &addresses,
            Database {
                fixture: &db,
                dsn: &dsn,
            },
            garage,
        );
        drop((ports.client, ports.operator));
        let ca = tls.ca;
        let client = trusted_client(&ca);
        let operator_origin = format!("http://{}", addresses.operator);
        let origin = format!("https://{}", addresses.client);
        let child = Self::start_http(&mut command, &client, &origin, &operator_origin).await;
        Self {
            db,
            directory,
            origin,
            transfer_origin: addresses.transfer_origin,
            client,
            ca,
            server_command: command,
            operator_origin,
            child,
            _edge: edge_task,
        }
    }

    pub async fn restart_http_in_place(&mut self) {
        self.stop_http();
        self.start_configured_http().await;
    }

    pub fn stop_http(&mut self) {
        self.child.stop().expect("stop the exact assembled server");
    }

    pub async fn start_http_on_recovered_primary(&mut self, mut dsn: Url, key: &[u8; 32]) {
        assert!(
            self.child.0.try_wait().unwrap().is_some(),
            "old issuer is still running"
        );
        assert_eq!(dsn.host_str(), Some("127.0.0.1"));
        dsn.set_password(Some("synthetic-fixture")).unwrap();
        dsn.set_query(None);
        let identity = self.db.store.identity();
        self.server_command
            .env(
                "CHECKLIST_SERVER_STORE_INCARNATION",
                identity.incarnation.to_string(),
            )
            .env(
                "CHECKLIST_SERVER_DATABASE_URL_FILE",
                put(&self.directory, "postgres-recovered", dsn.as_str()),
            )
            .env(
                "CHECKLIST_SERVER_ADMISSION_KEY_FILE",
                put(
                    &self.directory,
                    "fixture-admission-recovered",
                    encode_secret(key),
                ),
            );
        transfer_profile::configure(&mut self.server_command, identity);
        self.start_configured_http().await;
    }

    async fn start_configured_http(&mut self) {
        self.child = Self::start_http(
            &mut self.server_command,
            &self.client,
            &self.origin,
            &self.operator_origin,
        )
        .await;
    }

    async fn start_http(
        command: &mut Command,
        client: &Client,
        origin: &str,
        operator_origin: &str,
    ) -> ServerProcess {
        let mut child = ServerProcess(command.spawn().expect("launch the assembled server"));
        let readiness = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(1))
            .build()
            .expect("local operator readiness client");
        tokio::time::timeout(
            Duration::from_secs(10),
            wait_for_readiness(&mut child, client, &readiness, origin, operator_origin),
        )
        .await
        .expect("assembled server readiness deadline");
        child
    }
}

async fn wait_for_readiness(
    child: &mut ServerProcess,
    client: &Client,
    operator: &Client,
    origin: &str,
    operator_origin: &str,
) {
    loop {
        assert!(
            child
                .0
                .try_wait()
                .expect("assembled process status")
                .is_none(),
            "assembled server exited before becoming ready"
        );
        let client_ready = listener_ready(client, format!("{origin}/healthz")).await;
        let operator_ready = listener_ready(operator, format!("{operator_origin}/readyz")).await;
        if client_ready && operator_ready {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn listener_ready(client: &Client, url: String) -> bool {
    client
        .get(url)
        .send()
        .await
        .is_ok_and(|reply| reply.status() == StatusCode::OK)
}
