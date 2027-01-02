#!/bin/sh
# Run inside a disposable Linux host with the signed images preloaded.
set -eu
bundle=$(realpath "${1:?signed bundle directory required}")
public=$(realpath "${2:?trusted release public key required}")
cd "$(dirname "$0")"
python3 -B -c 'from pathlib import Path; import sys; from launch import verify_bundle
verify_bundle(Path(sys.argv[1]), Path(sys.argv[2]))' "$bundle" "$public"
image() {
    awk -v name="$1" 'index($2, name "@sha256:")==1 {print $2}' "$bundle/compose.yaml"
}
exec docker run --rm --network=none --pull=never --read-only --cpus=3 --memory=4g \
    --tmpfs=/tmp:exec,size=512m --tmpfs=/state:exec,size=1g \
    --tmpfs=/var/lib/postgresql:size=1m --security-opt=no-new-privileges \
    --cap-drop=ALL --cap-add=SETUID --cap-add=SETGID --cap-add=KILL --cap-add=FOWNER \
    --cap-add=FSETID --cap-add=CHOWN --cap-add=DAC_OVERRIDE \
    --mount="type=bind,source=$bundle,target=/bundle,readonly" \
    --mount="type=image,source=$(image dxflrs/garage),target=/objects,readonly" \
    --mount="type=image,source=$(image python),target=/python,readonly" \
    --env=LD_LIBRARY_PATH=/python/usr/local/lib --entrypoint=/python/usr/local/bin/python3 \
    "$(image postgres)" -B /bundle/source/check.py
