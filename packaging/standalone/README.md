# Checklist local service pilot

Synthetic qualification only. This package has no first owner, ingress for agents, production transfer receipt, scheduled backup or upgrade path. Keep it isolated from actual installations. The desktop integration and release checks are separate gates.

## Build offline media

Use a reviewed, warm Linux amd64 build of both Rust binaries. Run `build-guard.sh OUTPUT` from this checkout with a private TMPDIR to test the connected-descriptor module, verify the Go module graph and build the Caddy 2.11.9 guard. Place `checklist-server`, `checklist-transfer-edge`, `checklist-guard` and a verified Debian age-keygen 1.2.1 in one input directory. Save the three preloaded images as `images.tar` with Docker image save using the local tags postgres:19.0, dxflrs/garage:v2.6.0 and python:3.12-slim. The packager checks the exact index digests in compose.yaml and every referenced amd64 manifest, config and layer. It derives grants from the repository's migration contract.

Run `python3 -B package.py INPUT NEW_DIRECTORY PRIVATE_ED25519_KEY`. Use an isolated test key outside both directories. Transfer only the output directory. Verify the release public key separately through the operator channel. Do not trust a key or verifier received with unauthenticated media. The system must already have Python 3.11+, OpenSSL 3, Docker Engine 29.10.2 with containerd image store, Compose 5.8.1, GNOME Secret Service and secret-tool. The container engine belongs to the operator alone.

## Disposable qualification

With the images preloaded, run `sh qualify.sh DIRECTORY TRUSTED_PUBLIC_KEY` from the trusted source checkout. It checks the signed manifest and runs the actual service binaries in a private container with only loopback. Storage is tmpfs for this test only. It exercises a complete process restart on the same store, descriptor handoff, privilege denials, signature and endpoint pin refusals, client liveness, operator readiness, writer and backup locks, guard outage and recovery. For the separate Secret Service test run `dbus-run-session -- ./probe-secret.sh` from this directory with both HOME and TMPDIR set to an empty private disposable directory. No desktop session should be inherited.

## Clean Ubuntu Desktop 26.04 guest gate

Use a fresh x86-64 GNOME Wayland guest with networking disconnected, systemd 259, util-linux setpriv, an unassigned UID and GID 4014, free IPv4 loopback ports 18443 and 18444, and at least 4 GiB of available storage. Use only the isolated guest for the following checks.

1. Put the separately trusted Ed25519 public key at /etc/checklist-local/release.pub. Stage the root-owned payload at /opt/checklist-local with no group or other write permission. Run the independently trusted launcher as operator with `python3 -I -B launch.py new`. It verifies the exact file set, loads local images and starts the pinned Compose service. No registry contact is required. Compose runs with network mode none. Two transient systemd sockets receive the host connections. The API relay joins the container’s loopback network and forwards opaque TLS. The transfer guard lives in its own private network, adopts only the exact IPv4 transfer listener and passes connected descriptors to the private edge without reading any bytes. The launcher verifies both host TLS endpoints and stops the service on failure.
2. As the unprivileged desktop user run `python3 -B /opt/checklist-local/source/client.py`. Require a working unlocked Secret Service and both verified endpoints. Verify a locked or missing keyring fails without creating a file backend. Check externally that only 127.0.0.1 receives the two published ports. IPv6 is intentionally unpublished. Neither the Docker socket nor a private signing key is delivered to the client.
3. Exercise `stop` and `start` with the same launcher and repeat client verification. The private state directory contains PostgreSQL, Garage, recovery generations, local keys and isolated scratch. The public handoff contains only signed installation metadata, certificate trust and the installer pin. No system trust store is modified. Validate the same identity after a guest reboot.

## Recovery boundary

Stop before replacing any component. Preserve /var/lib/checklist-local as one unit, including the public handoff and private operator keys. Keep the exact verified payload available. A missing pin, partial setup, changed identity, expired leaf, changed payload or missing storage requires reconciliation with the operator. Never reinitialize a populated directory. No automatic recovery, certificate replacement, transfer qualification, migration or rollback is authorized by these tools. Retain an independently encrypted recovery copy and verify it on a second isolated host before any real use. The on-host backup worker alone cannot protect against disk loss.
