#!/usr/bin/env bash
# Build an immutable source capture, verify the stage, then replace only Checklist.
set -euo pipefail
MODE="${1:-run}"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="/Applications/Checklist.app"
case "$MODE" in run|--verify|--install|--install-stage|--stage|--rebuild-stage|--clean-stage|--debug|--logs|--telemetry) ;; *) echo "usage: $0 [--verify|--install|--install-stage|--stage|--rebuild-stage|--clean-stage|--debug|--logs|--telemetry]" >&2; exit 2;; esac
BUILD_SCOPE="${CHECKLIST_BUILD_SCOPE:-install}"
case "$BUILD_SCOPE" in install|measurement|test|private-copy) ;; *) echo "CHECKLIST_BUILD_SCOPE must be install, measurement, test or private-copy." >&2; exit 2;; esac
case "$MODE" in --stage|--rebuild-stage|--clean-stage) ;; *)
  if [ "$BUILD_SCOPE" != install ]; then echo "Scope $BUILD_SCOPE is not installable; use a stage-only mode." >&2; exit 2; fi;;
esac
export CHECKLIST_BUILD_SCOPE="$BUILD_SCOPE"
# CL-359: a stage-only build registers its build folder with ticket keys
# (--ticket KEY, repeatable, or CHECKLIST_TICKETS=CL-1,CL-2) and refuses without.
# Install modes record keys when given; --install-stage takes no keys.
TICKET_ARGS=()
OFFLINE_MEASUREMENT="${CHECKLIST_OFFLINE_MEASUREMENT:-}"
if [ "$MODE" != --install-stage ] && [ "$#" -gt 0 ]; then
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --offline-measurement) if [ "$#" -lt 2 ]; then echo "--offline-measurement needs a qualification receipt" >&2; exit 2; fi; OFFLINE_MEASUREMENT="$2"; shift 2;;
      --ticket) if [ "$#" -lt 2 ]; then echo "--ticket needs a key such as CL-10" >&2; exit 2; fi; TICKET_ARGS+=(--ticket "$2"); shift 2;;
      *) echo "Unknown argument: $1" >&2; exit 2;;
    esac
  done
fi
BUILD_TICKETS=""
case "$MODE" in
  --stage|--rebuild-stage|--clean-stage)
    BUILD_TICKETS="$(python3 "$ROOT_DIR/script/evidence_folder.py" tickets ${TICKET_ARGS[@]+"${TICKET_ARGS[@]}"})" || {
      echo "Stage builds create a build folder; register it with --ticket KEY or CHECKLIST_TICKETS." >&2; exit 2; };;
  --install-stage) ;;
  *)
    if [ "${#TICKET_ARGS[@]}" -gt 0 ] || [ -n "${CHECKLIST_TICKETS:-}" ]; then
      BUILD_TICKETS="$(python3 "$ROOT_DIR/script/evidence_folder.py" tickets ${TICKET_ARGS[@]+"${TICKET_ARGS[@]}"})" || exit 2
    fi;;
esac
BUILD_ROOT="$ROOT_DIR/.local/build"
mkdir -p "$BUILD_ROOT"
if ! mkdir "$BUILD_ROOT/.build-lock" 2>/dev/null; then
  echo "Another Checklist build owns $BUILD_ROOT/.build-lock; reconcile it before retrying." >&2
  exit 1
fi
BUILD_LOCK_OWNED=1
INSTALL_VERIFIED=0
INCOMING=""
STAGE_ASSEMBLY=""
BUILD_SOURCE=""
VERIFICATION_RECEIPT=""
PUBLICATION_HELPER="$ROOT_DIR/script/publication_lock.py"
PUBLICATION_FD=""
publication_acquire() {
  if [ -n "${CHECKLIST_PUBLICATION_FD:-}" ]; then
    case "$CHECKLIST_PUBLICATION_FD" in *[!0-9]*) echo "Invalid publication lock descriptor." >&2; return 1;; esac
    PUBLICATION_FD="$CHECKLIST_PUBLICATION_FD"
    python3 "$PUBLICATION_HELPER" --borrow "$PUBLICATION_FD"
  else
    local lock_path
    lock_path="$(python3 "$PUBLICATION_HELPER" --path)"
    exec 9<>"$lock_path"
    python3 "$PUBLICATION_HELPER" --acquire 9 "$1" "$$"
    PUBLICATION_FD=9
  fi
}
publication_release() {
  if [ -n "$PUBLICATION_FD" ]; then
    # Bash 3 needs the validated descriptor number in the redirection.
    # Close a borrowed copy too, before any post-install background process.
    eval "exec $PUBLICATION_FD>&-"
    unset CHECKLIST_PUBLICATION_FD
  fi
  PUBLICATION_FD=""
}
# Only generated output is made writable; never pass the immutable source here.
remove_generated() { chmod -R u+w "$1" && rm -rf "$1"; }
cleanup() {
  local status=$? cleanup_failed=0
  trap - EXIT
  trap '' HUP INT TERM
  if [ -n "$STAGE_ASSEMBLY" ] && [ -d "$STAGE_ASSEMBLY" ]; then
    remove_generated "$STAGE_ASSEMBLY" || { echo "Cleanup failed for generated stage: $STAGE_ASSEMBLY" >&2; cleanup_failed=1; }
  fi
  if [ -n "$VERIFICATION_RECEIPT" ]; then
    rm -f "$VERIFICATION_RECEIPT" || { echo "Cleanup failed for verification receipt: $VERIFICATION_RECEIPT" >&2; cleanup_failed=1; }
  fi
  if [ -n "${TIMING_FILE:-}" ]; then
    rm -f "$TIMING_FILE" || { echo "Cleanup failed for timing file: $TIMING_FILE" >&2; cleanup_failed=1; }
  fi
  if [ "$BUILD_LOCK_OWNED" = 1 ]; then
    rmdir "$BUILD_ROOT/.build-lock" || { echo "Cleanup failed to release build lock: $BUILD_ROOT/.build-lock" >&2; cleanup_failed=1; }
  fi
  if [ -n "$INCOMING" ] && [ -d "$INCOMING" ]; then echo "A verified install stage remains for reconciliation: $INCOMING" >&2; fi
  if [ "$status" = 0 ] && [ "$cleanup_failed" = 1 ] && [ "${INSTALL_VERIFIED:-0}" != 1 ]; then status=1; fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
TIMING_FILE="$(mktemp "$BUILD_ROOT/timing.XXXXXX")"
BUILD_HELPER="$ROOT_DIR/script/build_support.py"
phase() { python3 "$BUILD_HELPER" timing "$TIMING_FILE" "$@"; }
phase init
phase start capture
CONFIGURATION="${CHECKLIST_BUILD_CONFIGURATION:-release}"
case "$CONFIGURATION" in debug|release) ;; *) echo "CHECKLIST_BUILD_CONFIGURATION must be debug or release." >&2; exit 2;; esac
# Keep release -O, but retain per-file dependency records and object reuse.
SWIFT_FLAGS=()
BUILD_FLAGS=()
if [ "$CONFIGURATION" = release ]; then
  # Swift Build still plans WMO dependency outputs when only -Xswiftc changes.
  # Native SwiftPM supplies per-file output maps for incremental release.
  BUILD_FLAGS=(--build-system native)
  SWIFT_FLAGS=(-Xswiftc -no-whole-module-optimization -Xswiftc -incremental -Xswiftc -enable-batch-mode)
fi
if [ "${CHECKLIST_SIGN_IDENTITY+x}" = x ]; then
  SIGN_IDENTITY="${CHECKLIST_SIGN_IDENTITY:--}"
elif [ -f "$BUILD_ROOT/signing-identity" ]; then
  SIGN_IDENTITY="$(python3 - "$BUILD_ROOT/signing-identity" <<'PY'
import os,stat,sys
from pathlib import Path
path=Path(sys.argv[1]);metadata=path.lstat()
if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid!=os.getuid():raise SystemExit('Private signing selection must be an owned regular file.')
value=path.read_text().strip()
if not value or '\n' in value or '\r' in value:raise SystemExit('Private signing selection must contain one identity on one line.')
path.chmod(0o600)
print(value)
PY
)"
else
  SIGN_IDENTITY="-"
fi
export CHECKLIST_SIGN_IDENTITY="$SIGN_IDENTITY"
case "$MODE" in --stage|--rebuild-stage|--clean-stage)
  if [ "$BUILD_SCOPE" = install ] && [ "$SIGN_IDENTITY" = - ]; then
    python3 -I "$ROOT_DIR/script/install_signer_guard.py" --warn-stage "$DEST"
  fi;;
esac
if [ "$MODE" = --install-stage ]; then
  if [ "$#" = 4 ] && [ "$3" = --offline-measurement ]; then OFFLINE_MEASUREMENT="$4";
  elif [ "$#" != 2 ]; then echo "usage: $0 --install-stage CAPTURE_DIR [--offline-measurement FILE]" >&2; exit 2; fi
  CAPTURE_DIR="$(python3 - "$ROOT_DIR/script" "$2" <<'PYVERIFY'
import sys
sys.path.insert(0,sys.argv[1])
from verify_stage import verify
print(verify(sys.argv[2], for_install=True)[0])
PYVERIFY
)"
  SOURCE="$CAPTURE_DIR/source"
  STAGE_FINAL="$CAPTURE_DIR/Checklist.app"
  STAGE="$STAGE_FINAL"
else
capture_source() {
TOOLCHAIN_FILE="$(mktemp "$BUILD_ROOT/toolchain.XXXXXX")"
{ swift --version; xcrun --sdk macosx --show-sdk-version; uname -m; echo "$CONFIGURATION"; printf 'build_flag=%s\n' ${BUILD_FLAGS[@]+"${BUILD_FLAGS[@]}"}; printf 'swift_flag=%s\n' ${SWIFT_FLAGS[@]+"${SWIFT_FLAGS[@]}"}; } > "$TOOLCHAIN_FILE"
python3 - "$TOOLCHAIN_FILE" <<'PY'
import hashlib,os,sys
from pathlib import Path
# The selection affects the fingerprint. A private certificate label never
# becomes a source default, console diagnostic or bundled manifest field.
identity=os.environ['CHECKLIST_SIGN_IDENTITY']
with Path(sys.argv[1]).open('a') as output:output.write('signing_identity_sha256='+hashlib.sha256(identity.encode()).hexdigest()+'\n')
PY
CAPTURE_INFO="$(python3 - "$ROOT_DIR" "$BUILD_ROOT" "$TOOLCHAIN_FILE" "$CONFIGURATION" ${SWIFT_FLAGS[@]+"${SWIFT_FLAGS[@]}"} <<'PY'
import datetime,hashlib,json,os,plistlib,shutil,stat,sys,tempfile
from pathlib import Path
root,build,toolchain_file=map(Path,sys.argv[1:4]);configuration=sys.argv[4]
inventory_path=root/'script'/'build_input_inventory.py'
if inventory_path.is_symlink() or not inventory_path.is_file():raise SystemExit('Build inventory helper must be a regular captured source input.')
inventory_source=inventory_path.read_bytes()
inventory_sha256=hashlib.sha256(inventory_source).hexdigest()
inventory_namespace={'__name__':'checklist_build_input_inventory','__file__':str(inventory_path)}
exec(compile(inventory_source,str(inventory_path),'exec'),inventory_namespace)
input_roots=inventory_namespace['INPUT_ROOTS'];inventory=inventory_namespace['inventory']
for required in ['Package.swift','Package.resolved','Sources','Resources/AppIcon.icns','Resources/org.checklist.service.plist','Resources/org.checklist.coordination.plist']:
 if not (root/required).exists(): raise SystemExit('Required pinned build input missing: '+required)
before=inventory(root)
inventory_entry=next((entry for entry in before if entry['path']=='script/build_input_inventory.py'),None)
if not inventory_entry or inventory_entry['sha256']!=inventory_sha256:raise SystemExit('Build inventory helper changed while bootstrapping; capture again before building.')
toolchain=toolchain_file.read_text(); toolchain_file.unlink()
scope=os.environ['CHECKLIST_BUILD_SCOPE']
canonical=json.dumps({'inputs':before,'toolchain':toolchain,'configuration':configuration,'build_scope':scope},sort_keys=True,separators=(',',':')).encode()
fingerprint=hashlib.sha256(canonical).hexdigest(); destination=build/fingerprint
if not destination.exists():
 temporary=Path(tempfile.mkdtemp(prefix='capture-',dir=build));source=temporary/'source';source.mkdir()
 try:
  for entry in before:
   p=source/entry['path'];p.parent.mkdir(parents=True,exist_ok=True);shutil.copyfile(root/entry['path'],p);p.chmod(0o755 if entry['executable'] else 0o644)
  if inventory(source)!=before or inventory(root)!=before: raise RuntimeError('Build inputs changed while capturing. Capture again; the installed app is untouched.')
  sys.path.insert(0,str(source/'script'));from version import stage_version
  version_info=stage_version(source,build,scope);number=version_info['build_number']
  identity=os.environ['CHECKLIST_SIGN_IDENTITY']
  manifest={'schema_version':1,'source_fingerprint':fingerprint,'build_id':fingerprint[:16],'build_number':number,'source_root':str(root),'configuration':configuration,'swift_flags':sys.argv[5:],'toolchain':toolchain,'signing_profile':'ad-hoc' if identity=='-' else 'certificate','signing_identity_sha256':hashlib.sha256(identity.encode()).hexdigest(),'input_roots':input_roots,'inputs':before,'captured_at':datetime.datetime.now(datetime.timezone.utc).isoformat()}
  manifest.update(version_info)
  (temporary/'capture-manifest.json').write_text(json.dumps(manifest,indent=2)+'\n')
  for p in sorted(source.rglob('*'),reverse=True): p.chmod(0o555 if p.is_dir() or bool(p.stat().st_mode&stat.S_IXUSR) else 0o444)
  source.chmod(0o555);temporary.rename(destination)
 except BaseException:
  for p in temporary.rglob('*'):
   if p.is_dir():p.chmod(0o755)
  shutil.rmtree(temporary,ignore_errors=True);raise
else:
 manifest=json.loads((destination/'capture-manifest.json').read_text())
 if manifest['inputs']!=before or manifest['source_fingerprint']!=fingerprint or inventory(destination/'source')!=before: raise SystemExit('Existing source capture failed verification; preserve it and reconcile before retrying.')
print(str(destination)+'\n'+hashlib.sha256(toolchain.encode()).hexdigest()[:20])
PY
)"
CAPTURE_DIR="$(printf '%s\n' "$CAPTURE_INFO" | sed -n '1p')"
TOOLCHAIN_ID="$(printf '%s\n' "$CAPTURE_INFO" | sed -n '2p')"
SOURCE="$CAPTURE_DIR/source"
SCRATCH="$BUILD_ROOT/swiftpm-$TOOLCHAIN_ID"
STAGE_FINAL="$CAPTURE_DIR/Checklist.app"
STAGE="$STAGE_FINAL"
BUILD_HELPER="$SOURCE/script/build_support.py"
}
publication_acquire 'build source capture'
capture_source
if [ -n "$BUILD_TICKETS" ]; then
  # Record the keys next to the stage; a shared capture gains each later key.
  CHECKLIST_TICKETS="$BUILD_TICKETS" python3 "$ROOT_DIR/script/evidence_folder.py" register --kind build \
    --purpose "build_and_run.sh $MODE ($BUILD_SCOPE)" "$CAPTURE_DIR" >/dev/null
fi
phase stop capture
publication_release
compile_products() {
  phase start compile
  # Test-only barrier: keep Bash in an interruptible builtin, not waiting on Swift.
  if [ -n "${CHECKLIST_TEST_BUILD_SIGNAL_READY:-}" ]; then
    : > "$CHECKLIST_TEST_BUILD_SIGNAL_READY"
    IFS= read -r -t 20
  fi
  python3 "$BUILD_HELPER" sync "$CAPTURE_DIR" "$BUILD_SOURCE"
  if [ "$MODE" = --clean-stage ]; then
    swift package --package-path "$BUILD_SOURCE" --scratch-path "$SCRATCH" ${BUILD_FLAGS[@]+"${BUILD_FLAGS[@]}"} clean
  fi
  BIN_DIR="$(swift build --package-path "$BUILD_SOURCE" --scratch-path "$SCRATCH" --configuration "$CONFIGURATION" ${BUILD_FLAGS[@]+"${BUILD_FLAGS[@]}"} --force-resolved-versions ${SWIFT_FLAGS[@]+"${SWIFT_FLAGS[@]}"} --show-bin-path)"
  python3 "$BUILD_HELPER" clean-products "$BIN_DIR" "$SCRATCH"
  swift build --package-path "$BUILD_SOURCE" --scratch-path "$SCRATCH" --configuration "$CONFIGURATION" ${BUILD_FLAGS[@]+"${BUILD_FLAGS[@]}"} --force-resolved-versions ${SWIFT_FLAGS[@]+"${SWIFT_FLAGS[@]}"} --target ChecklistProducts
  python3 "$BUILD_HELPER" verify "$CAPTURE_DIR" "$BUILD_SOURCE"
  phase stop compile
}
assemble_stage() {
  phase start stage
  mkdir -p "$STAGE/Contents/MacOS" "$STAGE/Contents/Resources"
  for executable in ChecklistApp ChecklistService checklist; do
    cp "$BIN_DIR/$executable" "$STAGE/Contents/MacOS/$executable"
    chmod +x "$STAGE/Contents/MacOS/$executable"
  done
  for bundle in "$BIN_DIR"/*.bundle; do
    if [ -d "$bundle" ]; then ditto "$bundle" "$STAGE/Contents/Resources/$(basename "$bundle")"; fi
  done
  cat > "$STAGE/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>ChecklistApp</string>
<key>CFBundleIdentifier</key><string>org.checklist.app</string>
<key>CFBundleName</key><string>Checklist</string>
<key>CFBundleDisplayName</key><string>Checklist</string>
<key>CFBundleIconFile</key><string>AppIcon</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSPrincipalClass</key><string>NSApplication</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSHumanReadableCopyright</key><string>Checklist development build</string>
<key>CFBundleDocumentTypes</key><array><dict>
<key>CFBundleTypeName</key><string>Quick capture file</string>
<key>CFBundleTypeRole</key><string>Viewer</string>
<key>LSHandlerRank</key><string>None</string>
<key>LSItemContentTypes</key><array><string>public.item</string></array>
</dict></array>
</dict></plist>
PLIST
  CHECKLIST_PUBLICATION_FD="$PUBLICATION_FD" python3 "$SOURCE/script/version.py" --stamp "$CAPTURE_DIR" "$STAGE"
  for resource in skills plugins templates; do
    if [ -d "$SOURCE/$resource" ]; then ditto "$SOURCE/$resource" "$STAGE/Contents/Resources/$resource"; fi
  done
  cp "$SOURCE/Resources/AppIcon.icns" "$STAGE/Contents/Resources/AppIcon.icns"
  mkdir -p "$STAGE/Contents/Library/LaunchAgents"
  for agent_plist in org.checklist.service.plist org.checklist.coordination.plist; do
    cp "$SOURCE/Resources/$agent_plist" "$STAGE/Contents/Library/LaunchAgents/$agent_plist"
    chmod 644 "$STAGE/Contents/Library/LaunchAgents/$agent_plist"
    plutil -lint "$STAGE/Contents/Library/LaunchAgents/$agent_plist"
  done
  # ditto preserves read-only capture modes; generated resources must be removable.
  chmod -R u+w "$STAGE/Contents/Resources"
  phase stop stage
}
sign_stage() {
  phase start sign
  for executable in ChecklistService checklist; do codesign --force --sign "$SIGN_IDENTITY" --timestamp=none --identifier "org.checklist.$executable" "$STAGE/Contents/MacOS/$executable"; done
  codesign --force --sign "$SIGN_IDENTITY" --timestamp=none --identifier org.checklist.app "$STAGE"
  phase stop sign
}
if [ ! -d "$STAGE_FINAL" ] || [ "$MODE" = --rebuild-stage ] || [ "$MODE" = --clean-stage ]; then
  # A failed copy/build/sign never publishes a directory reusable as a full stage.
  STAGE_ASSEMBLY="$(mktemp -d "$CAPTURE_DIR/stage-XXXXXX")"
  STAGE="$STAGE_ASSEMBLY/Checklist.app"
  # One serialized lane per toolchain/profile keeps SwiftPM's package path
  # stable. Only verified capture bytes enter it; checkout edits cannot enter.
  BUILD_SOURCE="$BUILD_ROOT/lane-$TOOLCHAIN_ID/source"
  compile_products
  publication_acquire 'build stage'
  assemble_stage
  sign_stage
fi
fi
if [ "$MODE" = --install-stage ]; then phase stop capture; fi
if [ "$MODE" != --install-stage ] && [ -z "$PUBLICATION_FD" ]; then
  publication_acquire 'build stage'
fi
phase start verify
VERIFICATION_RECEIPT="$CAPTURE_DIR/build-verification.$$.json"
codesign --verify --deep --strict "$STAGE"
python3 - "$STAGE" "$CAPTURE_DIR" <<'PY'
import hashlib,json,plistlib,re,subprocess,sys
from pathlib import Path
stage,capture=map(Path,sys.argv[1:]);manifest=json.loads((capture/'capture-manifest.json').read_text())
if plistlib.loads((stage/'Contents/Info.plist').read_bytes()).get('CFBundleIconFile')!='AppIcon':raise SystemExit('The application icon is not declared; the installed bundle is untouched.')
icon=stage/'Contents/Resources/AppIcon.icns'
expected_icon=next(entry['sha256'] for entry in manifest['inputs'] if entry['path']=='Resources/AppIcon.icns')
if not icon.is_file() or hashlib.sha256(icon.read_bytes()).hexdigest()!=expected_icon:raise SystemExit('The application icon differs from the captured asset; the installed bundle is untouched.')
teams=[]
for path in [stage,stage/'Contents/MacOS/ChecklistService',stage/'Contents/MacOS/checklist']:
 result=subprocess.run(['codesign','-d','--verbose=4',str(path)],text=True,stdout=subprocess.PIPE,stderr=subprocess.PIPE,check=True)
 match=re.search(r'^TeamIdentifier=(.+)$',result.stderr,re.MULTILINE)
 teams.append(match.group(1) if match else None)
if len(set(teams))!=1:raise SystemExit('App and bundled helper signing teams differ; the installed bundle is untouched.')
if manifest['signing_profile']!='ad-hoc' and teams[0] in [None,'not set']:raise SystemExit('Selected certificate produced no signing team; the installed bundle is untouched.')
print('Verified one signing team across the app and both helpers ('+manifest['signing_profile']+').')
PY
# The captured tree is the build authority. The writer barrier ended after
# capture, so later checkout edits are provenance, not a reason to reject it.
python3 - "$CAPTURE_DIR" "$ROOT_DIR" "$STAGE" "${BUILD_SOURCE:-}" "$VERIFICATION_RECEIPT" <<'PY'
import datetime,hashlib,json,stat,sys
from pathlib import Path
capture,root,stage=map(Path,sys.argv[1:4]);manifest=json.loads((capture/'capture-manifest.json').read_text())
inventory_path=capture/'source'/'script'/'build_input_inventory.py'
inventory_entry=next((entry for entry in manifest['inputs'] if entry['path']=='script/build_input_inventory.py'),None)
if not inventory_entry or inventory_path.is_symlink() or not inventory_path.is_file():raise SystemExit('Captured inventory helper changed; the installed app is untouched.')
inventory_source=inventory_path.read_bytes()
if hashlib.sha256(inventory_source).hexdigest()!=inventory_entry['sha256']:raise SystemExit('Captured inventory helper changed; the installed app is untouched.')
inventory_namespace={'__name__':'checklist_build_input_inventory','__file__':str(inventory_path)}
exec(compile(inventory_source,str(inventory_path),'exec'),inventory_namespace)
inventory=inventory_namespace['inventory']
if inventory(capture/'source')!=manifest['inputs']:raise SystemExit('Immutable source capture changed during build; the installed app is untouched.')
receipt={'schema_version':1,'build_id':manifest['build_id'],'source_fingerprint':manifest['source_fingerprint'],'captured_source_verified':True,'verified_at':datetime.datetime.now(datetime.timezone.utc).isoformat()}
receipt['binary_sha256']={name:hashlib.sha256((stage/'Contents/MacOS'/name).read_bytes()).hexdigest() for name in ['ChecklistApp','ChecklistService','checklist']}
prior_path=capture/'build-verification.json'
prior=json.loads(prior_path.read_text()) if not sys.argv[4] and prior_path.exists() else {}
if prior.get('binary_sha256') is not None and prior['binary_sha256']!=receipt['binary_sha256']:raise SystemExit('Staged binaries differ from the completed build receipt; the installed app is untouched.')
receipt['stable_source_verified']=bool(sys.argv[4]) or prior.get('stable_source_verified',False)
if sys.argv[4] or prior.get('build_source'):receipt['build_source']=sys.argv[4] or prior['build_source']
try:
 current=inventory(root);receipt['checkout_changed_after_capture']=current!=manifest['inputs']
 receipt['checkout_inventory_sha256']=hashlib.sha256(json.dumps(current,sort_keys=True,separators=(',',':')).encode()).hexdigest()
 before={x['path']:x for x in manifest['inputs']};after={x['path']:x for x in current}
 changed=sorted(p for p in set(before)|set(after) if before.get(p)!=after.get(p))
 receipt['checkout_changed_paths']=changed[:100];receipt['checkout_changed_path_count']=len(changed)
except (OSError,RuntimeError) as error:
 receipt.update(checkout_changed_after_capture=True,checkout_comparison_error=str(error))
Path(sys.argv[5]).write_text(json.dumps(receipt,indent=2)+'\n')
print('Verified immutable source capture '+manifest['build_id'])
if receipt['checkout_changed_after_capture']:print('Checkout advanced after capture. This bundle contains the verified captured source, not the latest checkout.')
PY
if [ -n "$STAGE_ASSEMBLY" ]; then
  # Publish only the verified replacement; preserve a prior stage on failure.
  if [ -d "$STAGE_FINAL" ]; then
    mv "$STAGE_FINAL" "$STAGE_ASSEMBLY/previous.app"
    if ! mv "$STAGE" "$STAGE_FINAL"; then
      mv "$STAGE_ASSEMBLY/previous.app" "$STAGE_FINAL"
      exit 1
    fi
    remove_generated "$STAGE_ASSEMBLY/previous.app"
  else
    mv "$STAGE" "$STAGE_FINAL"
  fi
  rmdir "$STAGE_ASSEMBLY"
  STAGE_ASSEMBLY=""
  STAGE="$STAGE_FINAL"
fi
mv "$VERIFICATION_RECEIPT" "$CAPTURE_DIR/build-verification.json"
VERIFICATION_RECEIPT=""
phase stop verify
phase finish
save_timing() {
  python3 - "$CAPTURE_DIR" "$TIMING_FILE" <<'PYTIMING'
import json,sys
from pathlib import Path
capture,timing=map(Path,sys.argv[1:]);path=capture/'build-verification.json'
receipt=json.loads(path.read_text());receipt['timing']=json.loads(timing.read_text())
path.write_text(json.dumps(receipt,indent=2)+'\n')
with (capture/'build-timings.jsonl').open('a') as output:output.write(json.dumps(receipt['timing'])+'\n')
PYTIMING
}
save_timing
publication_release
case "$MODE" in --stage|--rebuild-stage|--clean-stage) echo "Staged $STAGE"; exit 0;; esac
phase start install
INSTALL_STARTED="$(date +%s)"
INSTALL_ID="$(date -u +%Y%m%dT%H%M%SZ)-$$"
INCOMING="/Applications/.Checklist-incoming-$INSTALL_ID.app"
PREVIOUS="/Applications/.Checklist-previous-$INSTALL_ID.app"
REJECTED="/Applications/.Checklist-rejected-$INSTALL_ID.app"
HAD_PREVIOUS=0
if [ -e "$INCOMING" ] || [ -e "$PREVIOUS" ]; then echo "Install paths already exist; reconcile them before retrying." >&2; exit 1; fi
publication_acquire 'build install'
if [ -e "$DEST" ]; then
  IDENTIFIER="$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$DEST/Contents/Info.plist" 2>/dev/null || true)"
  if [ "$IDENTIFIER" != org.checklist.app ]; then echo "Refusing to replace an unrelated application at $DEST." >&2; exit 1; fi
  # CL-513: refuse a signer change before anything stops (21 Nov 2026: an ad hoc stage over the
  # Developer ID installation; launchd refused the new service for about 10.5 minutes).
  python3 -I "$ROOT_DIR/script/install_signer_guard.py" "$DEST" "$STAGE" || exit 1
  HAD_PREVIOUS=1
fi
ditto "$STAGE" "$INCOMING"
codesign --verify --deep --strict "$INCOMING"
# Complete the protected copy and rehearsal while the old service still serves.
# Startup revalidates this preparation after the old writer has stopped.
UPGRADE_PREPARATION="$("$INCOMING/Contents/MacOS/ChecklistService" --prepare-upgrade)"
python3 "$SOURCE/script/upgrade_offline.py" "$UPGRADE_PREPARATION" "$CAPTURE_DIR" "$INCOMING/Contents/MacOS/ChecklistService" "$OFFLINE_MEASUREMENT"
# Installed verification is mandatory for the ordinary installation routes.
# Interactive modes retain their debugger/log launch behavior.
RECOVERY_ARGS=()
case "$MODE" in --debug|--logs|--telemetry) RECOVERY_ARGS+=(--replace-only);; esac
CHECKLIST_PUBLICATION_FD="$PUBLICATION_FD" python3 "$ROOT_DIR/script/install_recovery.py" "$ROOT_DIR" "$DEST" "$INCOMING" "$PREVIOUS" "$REJECTED" \
  "$UPGRADE_PREPARATION" "$INSTALL_STARTED" ${RECOVERY_ARGS[@]+"${RECOVERY_ARGS[@]}"}
# Verified installs report teardown failures without replacing their success.
if [ -z "${RECOVERY_ARGS[0]:-}" ]; then INSTALL_VERIFIED=1; fi
INCOMING=""
phase stop install
phase finish
save_timing
python3 - "$BUILD_ROOT" "$DEST" "$PREVIOUS" "$HAD_PREVIOUS" "$CAPTURE_DIR" <<'PY'
import json,sys
from pathlib import Path
build,dest,previous=map(Path,sys.argv[1:4]);record={'installed':str(dest),'previous_bundle':str(previous) if sys.argv[4]=='1' else None,'build':json.loads((dest/'Contents/Resources/build-info.json').read_text()),'database_backup_created_by_script':False}
record['verification']=json.loads((Path(sys.argv[5])/'build-verification.json').read_text())
record['timing']=record['verification']['timing']
(build/'last-install.json').write_text(json.dumps(record,indent=2)+'\n')
PY
echo "Installed $DEST"
if [ "$HAD_PREVIOUS" = 1 ]; then echo "Previous bundle retained at $PREVIOUS; it does not restore the store."; fi
if [ "$HAD_PREVIOUS" != 1 ]; then PREVIOUS=""; fi
# CL-423: Claude (~/.claude/skills) and Codex (~/.agents/skills) load their own skill copies.
# Copy the installed bundle skill there; changed copies with receipts and foreign copies are kept.
# Report only: a skill install failure never fails the app install.
python3 "$ROOT_DIR/script/install_skill.py" --apply --source "$DEST/Contents/Resources/skills/checklist" >"$CAPTURE_DIR/skill-install.jsonl" 2>"$CAPTURE_DIR/skill-install.stderr" || echo "Warning: the Checklist skill copies were not all installed; report: $CAPTURE_DIR/skill-install.jsonl" >&2
if [ -s "$CAPTURE_DIR/skill-install.stderr" ]; then cat "$CAPTURE_DIR/skill-install.stderr" >&2 || true; fi
echo "Skill install report: $CAPTURE_DIR/skill-install.jsonl"
POST_INSTALL_CLEANUP_ATTEMPT="$(date -u +%Y%m%dT%H%M%SZ)-$$" || POST_INSTALL_CLEANUP_ATTEMPT="unknown-time-$$"
if ! CHECKLIST_PUBLICATION_FD="$PUBLICATION_FD" \
  CHECKLIST_POST_INSTALL_CLEANUP_LOG="$CAPTURE_DIR/post-install-cleanup.jsonl" \
  CHECKLIST_POST_INSTALL_CLEANUP_ATTEMPT="$POST_INSTALL_CLEANUP_ATTEMPT" \
  python3 "$ROOT_DIR/script/retire_old_bundles.py" --after-install --keep "$PREVIOUS"; then
  echo "Warning: old Checklist bundles could not all move to the Trash; see the retirement output." >&2
fi
echo "After the installed checks pass, retire the previous bundle: python3 \"$ROOT_DIR/script/retire_old_bundles.py\" --retire-previous"
# Keep cleanup after installed checks and off the installation result path.
post_install_cleanup() {
  local cleanup_log="$CAPTURE_DIR/post-install-cleanup.jsonl"
  local release_status=0
  # Retain the receipts from previous cleanups of this capture.
  local cleanup_attempt="${POST_INSTALL_CLEANUP_ATTEMPT:-shell-$$}"
  printf '{"action":"post_install_cleanup_started","attempt":"%s"}\n' "$cleanup_attempt" >>"$cleanup_log" 2>/dev/null || true
  # A promotion parent still owns its borrowed descriptor. Keep the shell's
  # copy for the foreground apply and close it in the background subshell.
  if [ -z "${CHECKLIST_PUBLICATION_FD:-}" ] && [ -n "${PUBLICATION_FD:-}" ]; then
    publication_release || echo "Warning: could not close the installer publication descriptor." >&2
  fi
  # Hand back the installer lease before starting a separately leased cleanup.
  # A concurrent builder wins safely: cleanup refuses its held lock.
  # Installation has passed. A failed handback leaves the lock for
  # reconciliation and must not become an EXIT-trap installation failure.
  BUILD_LOCK_OWNED=0
  if rmdir "$BUILD_ROOT/.build-lock"; then
    (
      if [ -n "${PUBLICATION_FD:-}" ]; then publication_release || exit 1; fi
      exec nohup python3 - "$ROOT_DIR" "$CAPTURE_DIR" "$cleanup_attempt"
    ) >>"$cleanup_log" 2>&1 <<'PYCLEAN' &
import json, os, signal, subprocess, sys

worker = r"""
import json, os, stat, sys
from pathlib import Path
sys.path.insert(0,str(Path(sys.argv[1])/'script'))
from clean_builds import post_install_build

class BuildReceiptOutput:
    def __init__(self, stream):
        self.stream = stream
        self.pending = ''

    def write(self, text):
        # Keep each record in one append when the foreground shares this log.
        self.pending += text
        while '\n' in self.pending:
            line, self.pending = self.pending.split('\n', 1)
            self.write_line(line)
        return len(text)

    def write_line(self, line):
        try:
            row = json.loads(line)
        except ValueError:
            self.stream.write(line + '\n')
            self.stream.flush()
            return
        if isinstance(row, dict) and row.get('action') == 'trashed':
            try:
                destination = Path(row['trash'])
                entry = destination.lstat()
                parent = destination.parent.lstat()
                row['trash_identity'] = [entry.st_dev, entry.st_ino, stat.S_IFMT(entry.st_mode),
                                         getattr(entry, 'st_birthtime', None)]
                row['trash_parent_identity'] = [parent.st_dev, parent.st_ino,
                                                getattr(parent, 'st_birthtime', None)]
            except (OSError, KeyError):
                row['trash_identity'] = None
            line = json.dumps(row, sort_keys=True)
        self.stream.write(line + '\n')
        self.stream.flush()

    def flush(self):
        if self.pending:
            line, self.pending = self.pending, ''
            self.write_line(line)
        self.stream.flush()

sys.stdout = BuildReceiptOutput(sys.stdout)
try:
    status = post_install_build(*sys.argv[1:3])
except Exception as error:
    print('Cleanup refused: '+str(error), file=sys.stderr)
    status = 1
sys.exit(status)
"""
result = {'action': 'post_install_build_finished', 'attempt': sys.argv[3], 'status': 1}
try:
    child = subprocess.Popen([sys.executable, '-u', '-c', worker, *sys.argv[1:3]],
                             stdin=subprocess.DEVNULL, start_new_session=True)
    try:
        result['status'] = child.wait(timeout=120)
    except subprocess.TimeoutExpired:
        result['reason'] = 'background build cleanup reached its 120-second limit'
        try:
            os.killpg(child.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            child.wait(timeout=2)
        except subprocess.TimeoutExpired:
            result['reason'] = 'background build cleanup did not stop within the reporting limit'
except OSError as error:
    result['reason'] = str(error)
sys.stdout.write(json.dumps(result) + '\n')
sys.stdout.flush()
sys.exit(result['status'])
PYCLEAN
    echo "Build cleanup started in background (pid $!); report: $cleanup_log"
  else
    printf '{"action":"post_install_build_finished","attempt":"%s","status":1,"reason":"installer build lease handback failed"}\n' "$cleanup_attempt" >>"$cleanup_log" 2>/dev/null || true
    echo "Warning: build cleanup could not acquire its own lease; run script/clean_builds.py --preview." >&2
  fi
  # CL-372: status reads stay under the installer for native session authority.
  CHECKLIST_PUBLICATION_FD="${PUBLICATION_FD:-}" CHECKLIST_POST_INSTALL_CLEANUP_LOG="$cleanup_log" \
  CHECKLIST_POST_INSTALL_CLEANUP_ATTEMPT="$cleanup_attempt" \
    python3 - "$ROOT_DIR" >>"$cleanup_log" 2>&1 <<'PYRELEASE' || release_status=$?
import json, sys
from pathlib import Path
try:
    sys.path.insert(0,str(Path(sys.argv[1])/'script'))
    from clean_builds import post_install_release
    sys.exit(post_install_release(sys.argv[1]))
except Exception as error:
    print(json.dumps({'action':'post_install_release','release_done':{'status':'failed','reason':f'{type(error).__name__}: {error}'}}), flush=True)
    sys.exit(1)
PYRELEASE
  if [ -n "${PUBLICATION_FD:-}" ]; then
    publication_release || echo "Warning: could not close the installer publication descriptor." >&2
  fi
  case "$release_status" in
    0) echo "Post-install scratch cleanup finished; report: $cleanup_log" ;;
    2) echo "Warning: post-install scratch cleanup skipped (no session exported); report: $cleanup_log" >&2 ;;
    *) echo "Warning: post-install scratch cleanup incomplete; report: $cleanup_log" >&2 ;;
  esac
  local retry_log retry
  printf -v retry_log '%q' "$cleanup_log"
  retry="CHECKLIST_POST_INSTALL_CLEANUP_LOG=$retry_log python3 -c 'import sys; sys.path.insert(0, \"script\"); from clean_builds import post_install_release; sys.exit(post_install_release(\".\"))'"
  if [ "$release_status" = 2 ]; then
    printf '%s\n' 'From the installing session and its registered Checklist project folder, supply its actual native session ID if the host exports none.' \
      "  CHECKLIST_SESSION_ID=\"\$INSTALLING_SESSION_ID\" $retry" >&2
  elif [ "$release_status" != 0 ]; then
    printf '%s\n' 'From your registered Checklist project folder in the installing session, rerun the bounded post-install entry.' \
      "  $retry" >&2
  fi
  return 0
}
post_install_cleanup
# Interactive modes can wait indefinitely; retire older bundles before entering them.
case "$MODE" in
  --debug) lldb -- "$DEST/Contents/MacOS/ChecklistApp" ;;
  --logs|--telemetry) open -n "$DEST"; /usr/bin/log stream --info --style compact --predicate 'process == "ChecklistApp" OR process == "ChecklistService"' ;;
esac
