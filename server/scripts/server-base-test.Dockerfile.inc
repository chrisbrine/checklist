
FROM build AS server-base-test-build
ARG CHECKLIST_RELEASE_JOBS=16
RUN --mount=type=cache,id=checklist-release-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=checklist-release-workspace-${TARGETARCH},target=/workspace,sharing=locked \
    set -eu; \
    sh /usr/local/bin/sync-linux-build-input; \
    target="$(cat /rust-target)"; \
    messages=/tmp/server-base-test.json; \
    cargo --config /release-profile.toml test --locked --release --jobs "$CHECKLIST_RELEASE_JOBS" \
        --target "$target" -p checklist-difftest --test server_base --no-run \
        --message-format=json-render-diagnostics > "$messages"; \
    binary="$(awk -F '"executable":"' '/"name":"server_base"/ && NF == 2 {split($2, parts, "\""); print parts[1]}' "$messages")"; \
    test -f "$binary"; \
    program_headers="$(readelf -lW "$binary")"; \
    dynamic_section="$(readelf -dW "$binary")"; \
    if printf '%s\n%s\n' "$program_headers" "$dynamic_section" | grep -Eq 'INTERP|\(NEEDED\)'; then \
        echo "server_base links dynamically" >&2; \
        exit 1; \
    fi; \
    install -s "$binary" /artifacts/server_base

FROM binaries AS binaries-with-server-base-test
COPY --link --from=server-base-test-build /artifacts/server_base /server_base
