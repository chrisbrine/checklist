#!/usr/bin/env sh
set -eu

cd "$(dirname "$0")/.."

if [ "$#" -eq 0 ]; then
    set -- x86_64 aarch64
fi

for arch do
    case "$arch" in
        x86_64) platform=linux/amd64 ;;
        aarch64) platform=linux/arm64 ;;
        *)
            echo "usage: $0 [x86_64] [aarch64]" >&2
            exit 2
            ;;
    esac
    if [ "${CHECKLIST_BUILD_SERVER_BASE_TEST:-0}" = 1 ]; then
        cat Dockerfile scripts/server-base-test.Dockerfile.inc |
            docker buildx build --file - --platform "$platform" --target binaries-with-server-base-test \
                --output "type=local,dest=target/linux/$arch" .
    else
        docker buildx build --platform "$platform" --target binaries \
            --output "type=local,dest=target/linux/$arch" .
    fi
done
