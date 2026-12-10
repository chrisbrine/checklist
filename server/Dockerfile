# syntax=docker/dockerfile:1
FROM rust:1.96.0-alpine AS toolchain
RUN apk add --no-cache build-base binutils cmake linux-headers lld perl rsync
WORKDIR /workspace
ARG TARGETARCH
ENV SQLX_OFFLINE=true RUSTFLAGS="-C target-feature=+crt-static -C link-arg=-fuse-ld=lld"
RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) target=x86_64-unknown-linux-musl ;; \
        arm64) target=aarch64-unknown-linux-musl ;; \
        *) exit 2 ;; \
    esac; \
    printf '%s\n' "$target" > /rust-target

FROM toolchain AS build
ARG CHECKLIST_RELEASE_JOBS=16
COPY <<'TOML' /release-profile.toml
[profile.release]
opt-level = 1
incremental = true
lto = "off"

[profile.release.package."*"]
opt-level = 3
TOML
COPY Cargo.toml Cargo.lock rust-toolchain.toml /build-input/
COPY crates/ /build-input/crates/
COPY .sqlx/ /build-input/.sqlx/
COPY scripts/watch-sqlx.rs /build-input/scripts/watch-sqlx.rs
COPY scripts/sync-linux-build-input.sh /usr/local/bin/sync-linux-build-input
ARG CHECKLIST_BUILD_COMMIT=""
# Keep source timestamps and Cargo artifacts together at a fixed path.
RUN --mount=type=cache,id=checklist-release-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=checklist-release-workspace-${TARGETARCH},target=/workspace,sharing=locked \
    set -eu; \
    export CHECKLIST_BUILD_COMMIT; \
    sh /usr/local/bin/sync-linux-build-input; \
    target="$(cat /rust-target)"; \
    mkdir /artifacts; \
    install_release() { \
        binary="$1"; \
        source="target/$target/release/$binary"; \
        readelf -lW "$source" > /artifacts/program-headers; \
        readelf -dW "$source" > /artifacts/dynamic-section; \
        if grep -Eq 'INTERP' /artifacts/program-headers || grep -Eq '\(NEEDED\)' /artifacts/dynamic-section; then \
            echo "$binary links dynamically" >&2; \
            exit 1; \
        fi; \
        install -s "$source" "/artifacts/$binary"; \
    }; \
    cargo --config /release-profile.toml build --locked --release --jobs "$CHECKLIST_RELEASE_JOBS" \
        --target "$target" --bin checklist-transfer-edge; \
    install_release checklist-transfer-edge; \
    edge_hash="$(sha256sum /artifacts/checklist-transfer-edge)"; \
    CHECKLIST_TRANSFER_EDGE_SHA256="${edge_hash%% *}" \
        cargo --config /release-profile.toml build --locked --release --jobs "$CHECKLIST_RELEASE_JOBS" \
        --target "$target" --bin checklist-server --bin checklist; \
    install_release checklist-server; \
    install_release checklist; \
    test "$(/artifacts/checklist-server --transfer-edge-sha256)" = "${edge_hash%% *}"

FROM scratch AS binaries
COPY --link --from=build /artifacts/checklist-server /checklist-server
COPY --link --from=build /artifacts/checklist /checklist

FROM scratch AS fix35-binaries
COPY --link --from=build /artifacts/checklist-server /checklist-server
COPY --link --from=build /artifacts/checklist-transfer-edge /checklist-transfer-edge

FROM alpine:3.24 AS runtime
RUN apk add --no-cache ca-certificates
COPY --from=binaries /checklist-server /usr/local/bin/checklist-server
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/checklist-server"]
