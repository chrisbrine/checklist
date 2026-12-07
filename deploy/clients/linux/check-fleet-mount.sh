#!/usr/bin/env sh
set -eu

if [ "$#" -ne 4 ]; then
    echo "usage: $0 FLEET_IMAGE_ID ABSOLUTE_CLI_FILE CLI_SHA256 PROVIDER_UID" >&2
    exit 2
fi

CHECKLIST_PROBE_IMAGE=$1
CHECKLIST_PROBE_FILE=$2
CHECKLIST_PROBE_SHA256=$3
CHECKLIST_PROBE_UID=$4
printf '%s\n' "$CHECKLIST_PROBE_IMAGE" | grep -Eq '^sha256:[0-9a-f]{64}$'
printf '%s\n' "$CHECKLIST_PROBE_SHA256" | grep -Eq '^[0-9a-f]{64}$'
printf '%s\n' "$CHECKLIST_PROBE_UID" | grep -Eq '^[1-9][0-9]*$'
case "$CHECKLIST_PROBE_FILE" in
    /*) test -f "$CHECKLIST_PROBE_FILE" && test ! -L "$CHECKLIST_PROBE_FILE" ;;
    *) exit 2 ;;
esac
metadata=$(docker image inspect --format '{{.Id}} {{.Os}}/{{.Architecture}}{{if index .Config "Volumes"}} with volumes{{end}}' "$CHECKLIST_PROBE_IMAGE")
if [ "$metadata" != "$CHECKLIST_PROBE_IMAGE linux/amd64" ]; then
    echo 'expected the pinned linux/amd64 Fleet image with no image volumes' >&2
    exit 1
fi
export CHECKLIST_PROBE_IMAGE CHECKLIST_PROBE_FILE CHECKLIST_PROBE_SHA256 CHECKLIST_PROBE_UID

nonce=$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')
project="checklist-cli-probe-$$-$nonce"
compose() {
    timeout -k 5 30 docker compose --project-name "$project" -f - "$@" <<'YAML'
services:
  probe:
    image: "${CHECKLIST_PROBE_IMAGE:?}"
    platform: linux/amd64
    pull_policy: never
    labels:
      org.checklist.test: "1"
    network_mode: none
    read_only: true
    cap_drop: [ALL]
    security_opt: [no-new-privileges:true]
    healthcheck:
      disable: true
    user: "${CHECKLIST_PROBE_UID:?}:${CHECKLIST_PROBE_UID:?}"
    volumes:
      - type: bind
        source: "${CHECKLIST_PROBE_FILE:?}"
        target: /opt/checklist/bin/checklist
        read_only: true
        bind:
          create_host_path: false
    entrypoint: [/bin/sh]
    command:
      - -eu
      - -c
      - |
        file=$$1
        test -x "$$file"
        test ! -w "$$file"
        test "$$(stat -c '%u:%g %a' "$$file")" = '0:0 555'
        awk -v file="$$file" '$$5 == file && $$6 ~ /(^|,)ro(,|$$)/ {ok=1} END {exit !ok}' /proc/self/mountinfo
        printf '%s  %s\n' "$$2" "$$file" | sha256sum -c -
      - check
      - /opt/checklist/bin/checklist
      - "${CHECKLIST_PROBE_SHA256:?}"
YAML
}

trap 'compose down -v --remove-orphans' EXIT
trap 'exit 1' HUP INT TERM
compose up --abort-on-container-exit --exit-code-from probe
compose down -v --remove-orphans
scope="label=com.docker.compose.project=$project"
containers=$(docker container ls -aq --filter "$scope")
networks=$(docker network ls -q --filter "$scope")
volumes=$(docker volume ls -q --filter "$scope")
test -z "$containers$networks$volumes"
trap - EXIT HUP INT TERM
