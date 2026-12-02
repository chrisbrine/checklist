# syntax=docker/dockerfile:1
FROM rust:1.96.0-alpine AS build
ARG TARGETARCH
RUN apk add --no-cache build-base binutils cmake linux-headers perl
WORKDIR /workspace
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates/ crates/
COPY .sqlx/ .sqlx/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=checklist-target-${TARGETARCH},target=/workspace/target \
    set -eu; \
    case "$TARGETARCH" in \
        amd64) target=x86_64-unknown-linux-musl ;; \
        arm64) target=aarch64-unknown-linux-musl ;; \
        *) exit 2 ;; \
    esac; \
    SQLX_OFFLINE=true RUSTFLAGS="-C target-feature=+crt-static" cargo build --locked --release --jobs 6 \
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
