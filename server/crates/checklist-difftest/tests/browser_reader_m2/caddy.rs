use super::*;
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

pub(super) struct Proxy {
    client: reqwest::Client,
    url: String,
    process: Child,
}

impl Proxy {
    pub(super) async fn start(http: &Http) -> Option<Self> {
        let binary = std::env::var_os("CHECKLIST_TEST_CADDY")?;
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let scratch = PathBuf::from("/workspaces/.trash")
            .join(format!("checklist-m2-caddy-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&scratch).unwrap();
        configure(&scratch, port, http);
        let process = Command::new(binary)
            .args(["run", "--adapter", "caddyfile", "--config"])
            .arg(scratch.join("Caddyfile"))
            .stdout(Stdio::null())
            .stderr(File::create(scratch.join("stderr")).unwrap())
            .spawn()
            .unwrap();
        let proxy = Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
            url: format!("http://127.0.0.1:{port}"),
            process,
        };
        proxy.ready(&scratch).await;
        Some(proxy)
    }

    async fn ready(&self, scratch: &Path) {
        let ready = tokio::time::timeout(Duration::from_secs(3), self.wait_ready()).await;
        assert!(
            ready.is_ok(),
            "Caddy did not start. See {}",
            scratch.join("stderr").display()
        );
        eprintln!("Caddy served the private browser TLS fixture");
    }

    async fn wait_ready(&self) {
        let path = format!("{}/_fixture_ready", self.url);
        while !self
            .client
            .get(&path)
            .send()
            .await
            .is_ok_and(|response| response.status() == StatusCode::NO_CONTENT)
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub(super) fn get(&self, path: &str, reader: &Reader) -> RequestBuilder {
        net::browser_headers(self.client.get(format!("{}{path}", self.url)), reader)
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn configure(scratch: &Path, port: u16, http: &Http) {
    let ca = scratch.join("ca.pem");
    fs::write(&ca, &http.certificate).unwrap();
    let config = format!(
        "{{
            admin off
            persist_config off
            auto_https off
        }}
        http://127.0.0.1:{port} {{
            bind 127.0.0.1
            respond /_fixture_ready 204
            reverse_proxy https://{endpoint} {{
                header_up Host checklist.nalgrove.home.arpa:{upstream_port}
                transport http {{
                    local_address 127.0.0.78
                    versions 1.1
                    tls_server_name checklist.nalgrove.home.arpa
                    tls_trust_pool file {{
                        pem_file {}
                    }}
                }}
            }}
        }}",
        ca.display(),
        endpoint = http.endpoint,
        upstream_port = http.endpoint.port()
    );
    fs::write(scratch.join("Caddyfile"), config).unwrap();
}
