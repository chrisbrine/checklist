ARG BASE_IMAGE=rust:1.96.0-bookworm
FROM ${BASE_IMAGE}
ARG RUST_TOOLCHAIN=1.96.0
COPY rust-toolchain.toml /tmp/check-toolchain/rust-toolchain.toml
RUN set -eu; \
    rustup component add --toolchain "${RUST_TOOLCHAIN}" clippy rustfmt; \
    chmod -R a+rX,go-w "${RUSTUP_HOME}"; \
    cd /tmp/check-toolchain; \
    RUSTUP_DIST_SERVER=http://127.0.0.1:1 RUSTUP_UPDATE_ROOT=http://127.0.0.1:1 \
        setpriv --reuid 65534 --regid 65534 --clear-groups -- \
        sh -eu -c 'rustup show active-toolchain; rustc -vV; cargo clippy -V; clippy-driver -vV; rustfmt -V'; \
    rm -rf /tmp/check-toolchain
