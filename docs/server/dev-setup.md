# Local server development

Install Rust through rustup. The workspace pins Rust 1.100.1 with rustfmt and
Clippy. A C toolchain, CMake and Perl are needed for the native dependencies.
Run Cargo from `server/` so rustup uses the pin and Cargo reuses `server/target/`.

```sh
cd server
cargo build --locked --workspace
./scripts/check.sh
```

The check script runs formatting, Clippy with warnings treated as errors, and
workspace tests. The two binaries are `target/debug/checklist-server` and
`target/debug/checklist`.

## Start the local bundle

Use Docker Compose 2.23.1 or later. From the repository root, copy the
environment template and fill in its placeholders before starting Docker Compose.
Use a URL-safe PostgreSQL password containing only letters, digits, hyphens or
underscores. Compose inserts it into the connection URL. Use the Garage formats
in the table below. Set `CHECKLIST_PORT` in the environment or in `.env` to
change the default host port of 8080.

```sh
cd deploy/local
(umask 077; cp .env.example .env)
# Fill in the placeholders in .env.
docker compose up -d --build --wait
docker compose ps
curl --fail http://127.0.0.1:8080/healthz
docker compose exec server wget -q -O - http://127.0.0.1:8081/readyz
docker compose down
```

Compose publishes Checklist on IPv4 loopback. PostgreSQL and the Garage 2.6.0
S3 API stay on the Compose network. Garage RPC, the admin API and the web admin
UI listen only on loopback inside Garage's network namespace.

| `.env` variable | Value |
| --- | --- |
| `CHECKLIST_S3_BUCKET` | 3–63 lowercase ASCII letters, digits, hyphens or dots. Start and end with a letter or digit. Avoid adjacent dots, IPv4-shaped names, labels starting with `xn--`, and names ending in `-s3alias`. |
| `CHECKLIST_S3_ACCESS_KEY` | `GK` followed by 24 lowercase hex characters. Use the output of `openssl rand -hex 12` for the hex portion. |
| `CHECKLIST_S3_SECRET_KEY` | A random secret. Use `openssl rand -hex 32`. |
| `GARAGE_RPC_SECRET` | A separate 64-character hex secret. Use `openssl rand -hex 32`. |
| `GARAGE_ADMIN_TOKEN` | A separate random token. Use `openssl rand -hex 32`. |

Run `chmod 600 .env` on an existing environment file. The `garage-init`
service checks the bucket name, applies the single-node layout, then provisions
the bucket and key. Provisioning has a 45-second limit. The service grants
read, write and owner access to that bucket. The Checklist server waits for
Garage and PostgreSQL health checks and successful initializer exit. Inspect
`docker compose logs garage-init` if initialization fails.

PostgreSQL and Garage data stay under `deploy/local/data/` after shutdown.
Reuse the same Garage secrets, bucket and S3 key with that data. The initializer
refuses a retained key with a different secret or permissions outside the
configured bucket. Existing SeaweedFS data requires a separate S3 copy for use
with Garage.

`GET /health/live` and `GET /healthz` return HTTP 200 on the client listener.
On the loopback operator listener, `GET /health/ready` and `GET /readyz` run
`SELECT 1` in PostgreSQL and send a signed list request to the configured S3
bucket. One readiness probe runs at a time. Its dependency checks run in
parallel with a 3-second limit. Failure returns HTTP 503 with a bounded reason.
`GET /metrics` on that listener exposes the probe counters in Prometheus format.
The existing Compose health check can use `/readyz` on port 8080 from inside
its server container. Requests forwarded from outside the container cannot use
that alias.

After building from source, run the CLI against the bundle from the repository
root.

```sh
server/target/debug/checklist --version
server/target/debug/checklist server health --url http://127.0.0.1:8080
```

The CLI probes `/healthz` and exits nonzero on failure.

## Run the server directly

Start PostgreSQL and an S3-compatible server with an existing bucket. Set the
following environment variables, then run
`cargo run --locked --bin checklist-server` from `server/`.
Use nonempty, printable ASCII for the S3 region, access key and secret key.

| Variable | Value |
| --- | --- |
| `CHECKLIST_LISTEN_ADDR` | Loopback IP address and port. Defaults to `127.0.0.1:8080`. |
| `CHECKLIST_SERVER_OPERATOR_LISTEN_ADDR` | Loopback IP address and port for readiness and metrics. Defaults to `127.0.0.1:8081`. |
| `CHECKLIST_DATABASE_URL` | Required PostgreSQL connection URL. Percent-encode reserved characters in credentials. |
| `CHECKLIST_S3_ENDPOINT` | Required S3 endpoint URL. Use HTTPS outside the local setup. |
| `CHECKLIST_S3_REGION` | Required S3 signing region, such as `us-east-1`. |
| `CHECKLIST_S3_BUCKET` | Required bucket name with the syntax above. |
| `CHECKLIST_S3_ACCESS_KEY` | Required S3 access key. |
| `CHECKLIST_S3_SECRET_KEY` | Required S3 secret key. |
| `RUST_LOG` | Optional tracing filter. Defaults to `info`. |

The server writes structured JSON logs and gives outstanding requests up to
5 seconds to drain on SIGTERM or Ctrl-C.

## Build static Linux binaries

Run from `server/` with Docker Buildx and a running daemon.

```sh
./scripts/build-linux.sh
./scripts/build-linux.sh x86_64
CHECKLIST_BUILD_SERVER_BASE_TEST=1 ./scripts/build-linux.sh x86_64
```

The first command builds for both x86_64 and aarch64. The second builds for one
architecture. Buildx needs a builder that can execute the requested platform,
natively or with emulation. The Alpine builder uses musl and checks each
binary's ELF headers for a dynamic interpreter and shared libraries. The
stripped binaries export to `target/linux/<arch>/`. Compose uses the same
build stage for its server image. The optional third command also exports the
static `server_base` test binary. Run it in an isolated native Linux container
with loopback only and the artifact directory mounted read-only.
