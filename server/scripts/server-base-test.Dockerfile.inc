
FROM build AS server-base-test-build
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=checklist-target-${TARGETARCH},target=/workspace/target \
    set -eu; \
    case "$TARGETARCH" in \
        amd64) target=x86_64-unknown-linux-musl ;; \
        arm64) target=aarch64-unknown-linux-musl ;; \
        *) exit 2 ;; \
    esac; \
    RUSTFLAGS="-C target-feature=+crt-static" cargo test --locked --release --jobs 6 \
        --target "$target" -p checklist-difftest --test server_base --no-run \
        --message-format=json-render-diagnostics > target/server-base-test.json; \
    binary="$(awk -F '"executable":"' '/"name":"server_base"/ && NF == 2 {split($2, parts, "\""); print parts[1]}' target/server-base-test.json)"; \
    test -f "$binary"; \
    program_headers="$(readelf -lW "$binary")"; \
    dynamic_section="$(readelf -dW "$binary")"; \
    if printf '%s\n%s\n' "$program_headers" "$dynamic_section" | grep -Eq 'INTERP|\(NEEDED\)'; then \
        echo "server_base links dynamically" >&2; \
        exit 1; \
    fi; \
    install -s "$binary" /artifacts/server_base

FROM binaries AS binaries-with-server-base-test
COPY --from=server-base-test-build /artifacts/server_base /server_base
