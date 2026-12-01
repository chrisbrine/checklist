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
    docker buildx build --platform "$platform" --target binaries \
        --output "type=local,dest=target/linux/$arch" .
done
