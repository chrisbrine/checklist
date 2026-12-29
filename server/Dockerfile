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

FROM toolchain AS build-input
ARG CHECKLIST_RELEASE_JOBS=16
COPY <<'TOML' /release-profile.toml
[profile.release]
opt-level = 3
incremental = false
lto = "thin"
strip = "symbols"
TOML
COPY Cargo.toml Cargo.lock rust-toolchain.toml /build-input/
COPY crates/ /build-input/crates/
COPY .sqlx/ /build-input/.sqlx/
COPY scripts/watch-sqlx.rs /build-input/scripts/watch-sqlx.rs
COPY scripts/sync-linux-build-input.sh /usr/local/bin/sync-linux-build-input

FROM build-input AS build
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

# What this server answers to the shared pages, for the check of the apps in use before a deploy (CL-1028). No image that goes live has a part of it.
# Give it the repository: docker buildx build --target page-answers --build-context repository=.. --output DIR .
FROM build-input AS page-suites
COPY --from=repository apps/macos/Tests/Shared/ /repository/apps/macos/Tests/Shared/
COPY --from=repository deploy/nalgrove/README.md /repository/deploy/nalgrove/README.md
RUN --mount=type=cache,id=checklist-release-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=checklist-release-workspace-${TARGETARCH},target=/workspace,sharing=locked \
    set -eu; \
    sh /usr/local/bin/sync-linux-build-input; \
    mkdir -p target/page-suites /suites; \
    rsync -rlc --delete /repository/ target/page-suites/; \
    ln -s /workspace/target/page-suites/apps /workspace/target/page-suites/deploy /; \
    CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_DEBUG=0 cargo test --locked --no-run --jobs "$CHECKLIST_RELEASE_JOBS" --target "$(cat /rust-target)" \
        --message-format=json-render-diagnostics -p checklist-difftest --test browser_media_review --test browser_requests --test browser_ticket_records --test browser_tickets --test browser_workspace_overview --test browser_workspace_people \
        > /suites/build.json; \
    sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' /suites/build.json | while read -r suite; do \
        name="${suite##*/}"; install -s "$suite" "/suites/${name%-*}"; \
    done

FROM postgres:19.0-alpine AS page-suite
COPY scripts/page-suite.sh /page-suite.sh

FROM page-suite AS browser-media-review
COPY --from=page-suites /suites/browser_media_review /suite
RUN --network=none --mount=type=tmpfs,target=/pg sh /page-suite.sh

FROM page-suite AS browser-requests
COPY --from=page-suites /suites/browser_requests /suite
RUN --network=none --mount=type=tmpfs,target=/pg sh /page-suite.sh

FROM page-suite AS browser-ticket-records
COPY --from=page-suites /suites/browser_ticket_records /suite
RUN --network=none --mount=type=tmpfs,target=/pg sh /page-suite.sh

FROM page-suite AS browser-tickets
COPY --from=page-suites /suites/browser_tickets /suite
RUN --network=none --mount=type=tmpfs,target=/pg sh /page-suite.sh

FROM page-suite AS browser-workspace-overview
COPY --from=page-suites /suites/browser_workspace_overview /suite
RUN --network=none --mount=type=tmpfs,target=/pg sh /page-suite.sh

FROM page-suite AS browser-workspace-people
COPY --from=page-suites /suites/browser_workspace_people /suite
RUN --network=none --mount=type=tmpfs,target=/pg sh /page-suite.sh

FROM scratch AS page-answers
COPY --from=browser-media-review /tmp/answers.jsonl /browser_media_review.jsonl
COPY --from=browser-requests /tmp/answers.jsonl /browser_requests.jsonl
COPY --from=browser-ticket-records /tmp/answers.jsonl /browser_ticket_records.jsonl
COPY --from=browser-tickets /tmp/answers.jsonl /browser_tickets.jsonl
COPY --from=browser-workspace-overview /tmp/answers.jsonl /browser_workspace_overview.jsonl
COPY --from=browser-workspace-people /tmp/answers.jsonl /browser_workspace_people.jsonl

FROM alpine:3.24 AS runtime
RUN apk add --no-cache ca-certificates
# Omit background_thread:true on musl (tikv-jemalloc-sys NO_BG_THREAD_TARGETS = ["musl"]).
ENV _RJEM_MALLOC_CONF="dirty_decay_ms:1000,muzzy_decay_ms:2000,narenas:4"
COPY --from=binaries /checklist-server /usr/local/bin/checklist-server
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/checklist-server"]
