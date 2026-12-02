# syntax=docker/dockerfile:1
FROM rust:1.96.0-alpine AS chef
RUN apk add --no-cache build-base binutils cmake linux-headers lld perl
WORKDIR /workspace
COPY rust-toolchain.toml ./
RUN cargo install --locked --version 0.1.78 cargo-chef

FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
RUN cargo chef prepare --recipe-path /recipe.json

FROM chef AS dependencies
ARG TARGETARCH
ENV SQLX_OFFLINE=true RUSTFLAGS="-C target-feature=+crt-static -C link-arg=-fuse-ld=lld"
COPY --from=planner /recipe.json /recipe.json
RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) target=x86_64-unknown-linux-musl ;; \
        arm64) target=aarch64-unknown-linux-musl ;; \
        *) exit 2 ;; \
    esac; \
    printf '%s\n' "$target" > /rust-target; \
    cargo chef cook --locked --release --jobs 6 --target "$target" \
        --bin checklist-server --bin checklist --recipe-path /recipe.json

FROM dependencies AS build
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY .sqlx/ .sqlx/
RUN --mount=type=cache,id=checklist-release-${TARGETARCH},from=dependencies,source=/workspace/target,target=/workspace/target,sharing=locked \
    set -eu; \
    target="$(cat /rust-target)"; \
    cargo build --locked --release --jobs 6 \
        --target "$target" --bin checklist-server --bin checklist; \
    mkdir /artifacts; \
    for binary in checklist-server checklist; do \
        source="target/$target/release/$binary"; \
        readelf -lW "$source" > /artifacts/program-headers; \
        readelf -dW "$source" > /artifacts/dynamic-section; \
        if grep -Eq 'INTERP' /artifacts/program-headers || grep -Eq '\(NEEDED\)' /artifacts/dynamic-section; then \
            echo "$binary links dynamically" >&2; \
            exit 1; \
        fi; \
        install -s "$source" "/artifacts/$binary"; \
    done

FROM scratch AS binaries
COPY --from=build /artifacts/checklist-server /checklist-server
COPY --from=build /artifacts/checklist /checklist

FROM alpine:3.24 AS runtime
RUN apk add --no-cache ca-certificates
COPY --from=binaries /checklist-server /usr/local/bin/checklist-server
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/checklist-server"]
