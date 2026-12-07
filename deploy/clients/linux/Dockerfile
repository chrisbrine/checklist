# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
FROM rust:1.96.0-alpine@sha256:42cc159f02dd5f56e62f5131c54fb3c321050ba5660b04e54d348f3e21ac1dbf AS rust-base

FROM rust-base AS packages
WORKDIR /apk
COPY apk-amd64.sha256 /apk/
RUN set -eu; \
    mirror=https://dl-cdn.alpinelinux.org/alpine/v3.24; \
    awk '{print $2}' apk-amd64.sha256 | while IFS= read -r file; do \
        wget -q -O "$file" "$mirror/main/x86_64/${file#./}" || \
            wget -q -O "$file" "$mirror/community/x86_64/${file#./}"; \
    done; \
    sha256sum -cs apk-amd64.sha256

FROM rust-base AS toolchain
RUN --network=none --mount=type=bind,from=packages,source=/apk,target=/apk \
    apk add --no-network /apk/*.apk

FROM toolchain AS builder
WORKDIR /workspace
COPY server/ /build-input/
COPY apk-amd64.sha256 /build-input-apk-lock
ENV SQLX_OFFLINE=true RUSTFLAGS="-C target-feature=+crt-static -C link-arg=-fuse-ld=lld"
ARG TARGETPLATFORM
ARG CONTEXT_SHA256
RUN --mount=type=cache,id=checklist-lane-c-cli-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=checklist-lane-c-cli-amd64,target=/workspace,sharing=locked \
    set -eu; \
    test "$TARGETPLATFORM" = linux/amd64; \
    printf '%s\n' "$CONTEXT_SHA256" | grep -Eq '^[0-9a-f]{64}$'; \
    rsync -rlc --delete --exclude=/target /build-input/ /workspace/; \
    target=x86_64-unknown-linux-musl; \
    cargo build --locked --release --jobs 6 --target "$target" -p checklist-cli --bin checklist; \
    mkdir /release; \
    install -m 0555 -s "target/$target/release/checklist" /release/checklist; \
    readelf -hW /release/checklist > /tmp/elf-header; \
    readelf -lW /release/checklist > /tmp/elf-program; \
    readelf -dW /release/checklist > /tmp/elf-dynamic; \
    grep -Eq 'Class:[[:space:]]+ELF64' /tmp/elf-header; \
    grep -Eq 'Machine:[[:space:]]+Advanced Micro Devices X86-64' /tmp/elf-header; \
    if grep -Eq 'INTERP' /tmp/elf-program || grep -Eq '\(NEEDED\)' /tmp/elf-dynamic; then \
        echo 'checklist requires shared libraries' >&2; exit 1; \
    fi; \
    lock="$(sha256sum Cargo.lock)"; \
    apk_lock="$(sha256sum /build-input-apk-lock)"; \
    rustc="$(rustc --version)"; \
    cd /release; \
    sha256sum checklist > SHA256SUMS; \
    printf 'context_sha256=%s\ncargo_lock_sha256=%s\napk_lock_sha256=%s\nrust_target=%s\nrustc=%s\n' \
        "$CONTEXT_SHA256" "${lock%% *}" "${apk_lock%% *}" "$target" "$rustc" > provenance.txt; \
    chmod 0444 SHA256SUMS provenance.txt

FROM scratch AS release
COPY --from=builder /release/ /
