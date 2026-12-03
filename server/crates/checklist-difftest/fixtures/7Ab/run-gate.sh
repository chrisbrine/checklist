#!/usr/bin/env bash
# Run the package gate with its pending selector and module registration in memory.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../../../../.." && pwd)
cd "$repo"
export CHECKLIST_SERVICE_GATE_LEASE_WAIT_SECONDS=900
exec bash -c '
    cat() {
        if [[ $# == 1 && $1 == scripts/service-gates-remote.sh ]]; then
            selection=()
            if [[ ${CHECKLIST_7AB_SKIP_RESUME:-0} == 1 ]]; then
                selection=(-e "/case_filters=()/a\\
        case_filters+=(--skip exact_capture_resume_and_conflicting_receipts)
")
            fi
            if [[ ${CHECKLIST_7AB_SKIP_ANCHOR:-0} == 1 ]]; then
                selection+=(-e "/case_filters=()/a\\
        case_filters+=(--skip contradictory_anchor_leaves_destination_unprojected)
")
            fi
            if [[ -n ${CHECKLIST_7AB_EXACT_CASE:-} ]]; then
                [[ $CHECKLIST_7AB_EXACT_CASE =~ ^[a-z0-9_]+(,[a-z0-9_]+)*$ ]] || exit 2
                selection+=(-e "/case_filters=()/a\\
        case_filters+=(--exact ${CHECKLIST_7AB_EXACT_CASE//,/ })
")
            fi
            sed "${selection[@]}" -e "/^        catalog) has_assembly/i\\
        move_import) has_s3=true; has_db=true; has_client=true ;;
" -e "/^cargo_env=(/a\\
    -e CARGO_TARGET_DIR=/scratch/server/target/lane-7a -e RUSTC_WRAPPER=/scratch/server/crates/checklist-difftest/fixtures/7Ab/register-importer.py
" -e "s|/scratch/server/target/debug/checklist)|/scratch/server/target/lane-7a/debug/checklist)|" \
                -e "/echo .*Garage 2.6.0 initialized/a\\
    cargo_env+=(-e \"CHECKLIST_7AB_S3_ACCESS=\$key\" -e \"CHECKLIST_7AB_S3_SECRET=\$secret\" -e \"CHECKLIST_7AB_S3_BUCKET=\$(fixture_constant MANAGED)\")
" "$1"
        else
            command cat "$@"
        fi
    }
    source /dev/stdin <<< "$(sed "s|^selection=.*|selection=move_import|" "$0")"
' server/scripts/service-gates.sh
