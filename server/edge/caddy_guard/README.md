# Checklist object transfer guard

The object origin needs a dedicated Linux TCP listener. Caddy's
`checklist_transfer_guard` app accepts connections and passes each connected
descriptor to `checklist-transfer-edge` over a private Unix socket. Caddy closes
its reference immediately. The app handles no TLS records or HTTP bytes. It
has no reverse proxy, retry target, or fallback route. Ordinary Caddy sites
keep their own listeners.

The edge owns the client-facing guard and Garage serving hop in the same
process. They share one private admission value. For a PUT, the nonblocking
write to Garage hands off a borrowed TLS record under the primary's shared
authority fence. The primary locks current authority, the exact grant and
object, the admission and the upload reservation in one statement. For a GET,
the handoff, the TLS queue and the client socket send each check the fence. No transport
readiness wait runs under the fence. Both sockets abort on drop on failed
checks and deadline. The edge waits for acknowledgment of all application output
before sending the TLS close alert. If the peer has sent a TCP FIN and the alert
cannot drain, the edge aborts the socket and discards the alert. The primary
records both ends only after the edge closes the sockets and drops pending frames.
An uncertain end proof retains capacity through the deadline.

## Capacity and byte accounting

The primary reserves before the edge opens a Garage socket or allocates a
transfer buffer. It admits 32 streams globally and two per issuer across grants.
Each admission reserves 64 KiB. The 2 MiB total remains charged until both ends
finish or the deadline passes. One local admission enters the two-connection
control lane at a time. Already admitted streams have priority over new
admissions. A stalled stream checks authority at least once every 500 ms when
the primary is responsive. The absolute deadline covers both directions even
during a primary or network stall.

For a GET, the Garage hop has a 4 KiB head/tail, a 4 KiB working slice and
a 10 KiB TCP output cap. For a PUT, the hop has the same head/tail, no working
slice and an 18 KiB TCP output cap. It borrows a record from decrypted input.
The client-facing hop reserves up to 20 KiB of decrypted input, a 4 KiB
head/tail, a 4 KiB ciphertext buffer, one 4 KiB plaintext-equivalent TLS record
and a 10 KiB TCP output cap. The per-transfer total is at most 64 KiB.
Rustls also reserves at most 64 bytes of overhead for the outbound record.
The hops share one borrowed transfer chunk and have no inter-hop byte queue.
Linux `TIOCOUTQ` checks queue space before each send. No HTTP, SDK or Go
response writer queues transfer bytes. The transfer TLS profile is TLS 1.3
with HTTP/1.1, with early data, tickets, and connection reuse disabled.
Handshake and request parsing have a separate 40-connection, five-second limit.

## Integration

Build Caddy with this Go module and register the app in JSON. The example is
a loopback-only listener for a disposable fixture.

```json
{
  "apps": {
    "checklist_transfer_guard": {
      "listen": "127.0.0.1:23902",
      "edge_socket": "/run/checklist-transfer/edge.sock"
    }
  }
}
```

Use a dedicated IP for the deployed object origin on port 443. Other Caddy
sites must avoid a wildcard listener covering that IP and port. Provision
and rotate the origin certificate at the Rust edge. The Caddy app accepts a
literal IP and single port. It uses Caddy's listener lifecycle during reload.

Build `cargo build --locked -p checklist-transfer-edge --bin checklist-transfer-edge`.
Supervise that binary separately from `checklist-server`. Configure it with the
following environment variables. Use file mounts for credentials and keys.

| Variable | Value |
| --- | --- |
| `CHECKLIST_EDGE_ORIGIN` | Canonical HTTPS signer origin with no path |
| `CHECKLIST_EDGE_GARAGE_ADDR` | Numeric loopback address in the shared private sidecar network namespace |
| `CHECKLIST_EDGE_MANAGED_BUCKET` | Managed Garage alias, normally `checklist-managed` |
| `CHECKLIST_EDGE_EXPORT_BUCKET` | Portable export alias, normally `checklist-exports` |
| `CHECKLIST_EDGE_DATABASE_URL_FILE` | Primary address and least-privilege transfer database role |
| `CHECKLIST_EDGE_DATABASE_CA_FILE` | Optional PEM trust root for the primary |
| `CHECKLIST_EDGE_SERVER_ID`, `CHECKLIST_EDGE_INCARNATION` | Expected installation and incarnation IDs from the trusted operator configuration |
| `CHECKLIST_EDGE_TLS_CERT_FILE`, `CHECKLIST_EDGE_TLS_KEY_FILE` | PEM chain and key for the object hostname |
| `CHECKLIST_EDGE_CADDY_SOCKET` | Absolute path in the edge's dedicated runtime directory |
| `CHECKLIST_EDGE_CADDY_UID` | OS peer UID of the Caddy process |

Use a stable runtime directory with trusted ancestors. The edge UID must own
the directory. Use the Caddy group and directory mode `2750` so the edge's
`0660` socket inherits the group. Only the edge owner may write in the
directory. Provision one directory per edge instance. The edge locks
the directory while serving. On restart it replaces an owner-matched socket
only when the lock is free and the old socket refuses connections. If upgrading
from a binary without this lock, stop it before starting the new binary.

Use the [Nalgrove transfer-edge grants and verification](../../../deploy/nalgrove/README.md#initialize-or-migrate-the-intended-target).
The edge login reads the authority and transfer relations, takes row locks,
and inserts and updates only the listed `transfer_admissions` columns.
Scope the database role and private network separately
from Garage credentials. The edge itself needs no Garage key. The API signer
uses only managed and portable export credentials. The maintenance role alone
can dispatch a final copy. The operator recovery bucket uses separate
credentials and network access.

Package 4A must persist `SignedTransfer.binding` as the grant locator. It owns
the authorized role/capability, grant creation, hold window, upload transition
to `copying`, and publication. Agent grants include the checked
`AgentScope`. The edge reads the 5A broker authorities for agent admissions
and sends. Retain the dispatched upload record until its final key is
settled. Never recycle a staged or final key after a lost outcome.

Keep raw URIs, capabilities, headers, and object names out of Caddy, edge and
Garage logs. Set `RUST_LOG=off` on Garage. Disable Garage's raw URI tracing
by omitting `admin.trace_sink` from its configuration. Garage 2.6.0 attaches
the full URI to its request span.

For the 2C gate, wrap `cargo test --locked -p checklist-difftest --test s3_backend`
with `bash crates/checklist-difftest/tests/s3_backend/run-with-garage-log-check.sh GARAGE_CONTAINER`
from the server workspace on the Docker host. Pass the Docker Cargo command
if Cargo runs in a container. Scan only counts. Package 8A qualifies the
deployed listener, certificate, firewall, primary credential, bounded output
path, and zero signed-query markers in logs and trace sinks before the API
issues grants.
