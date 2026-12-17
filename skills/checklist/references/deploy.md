# Deploy Checklist on Nalgrove

A server deploy is a coordinated rollout. It is finished only when Checklist web is open again.

1. Deploy only a reviewed `origin/main` tip, as the release owner or with the owner's go-ahead.
   - Migration deploys fail closed without an owner-controlled protected-upgrade record, `/var/lib/checklist-records/protected-upgrade/<forward release sha256>.json`. Build it from a protected backup, restore witness, readback and role rehearsal (Fleet `stacks/checklist/README.md`; the migration 070218 deployment log on Nalgrove is the worked procedure), then take about 45 minutes of downtime. CL-697 tracks building it in the runner.
   - Standing owner authorization (16 December 2026): an AI release owner may use the backup pool, the backup age identity `/srv/appdata/.secrets/checklist/backup-age-key` (as root) and the protected-upgrade downtime for this without asking. Pass only that file's path to the documented tools; never print, copy, log or commit its contents. Every other `/srv/appdata/.secrets` path stays forbidden and the backup guard is unchanged. Keep backup contents private; record each run in `/evidence/nalgrove/`.
2. Run `/shared/bin/checklist-deploy <40-char sha> --wait`. It builds and switches the native Rust server (`checklist-server` + `checklist-transfer-edge`), and every switch closes the browser gate. Its last stage, `web_reopen` (Fleet CL-589), reopens the web by itself when two things hold:
   - The deploy applied no migration.
   - The staged web release, including the gateway image, equals the open one except for the native switch.

   It reruns the stock-Caddy checks and writes an honest qualification record. In that case the run ends `state=succeeded`.
3. Otherwise the run ends `state=succeeded_web_closed`, meaning the web is verifiably closed, or `succeeded_web_failed`, meaning its state is unverified: check `web-status` first. The command prints `WEB NOT OPEN …` and exits 3, and `web_action` names the web release to qualify. Never report such a deploy as done.
4. Check as root on Nalgrove with `cd /opt/fleet && bash stacks/checklist/manage.sh web-status`. Done means `web=open release=<sha> readiness=ready`.
   - A bare `curl` to `:8444/` answers 404 by design.
   - Probe with `Sec-Fetch-Mode: navigate` and `Sec-Fetch-Dest: document`. That gives a 303 to the sign-in page.
5. To reopen by hand, run `manage.sh web-open <web_release_sha256>`. It needs a root-owned 0400 qualification record at `/srv/appdata/checklist/web-qualification/<sha>.json`, with each evidence file stored by its SHA-256 in `evidence/` (0400).
   - Carry earlier evidence only for parts that are byte-identical. Compare the gateway, assets, Caddy files, gateway settings, profiles and edge image in `web-releases/<sha>/`.
   - Record fresh `native_controls` and `protected_copy` evidence for the new native build. State what you did not run. Never copy a native check you did not run.
   - A changed frontend or gateway needs fresh web checks; nothing carries.
6. A web release's record pins its native slot, so after a switch only the newly staged release can open. The open release's gateway image stays tagged `checklist-web-gateway:open-retained` until the next release opens.
7. Client deploys: build and sign the current macOS client (`apps/macos/`) on adama via `apps/macos/scripts/deploy_mac.sh <commit>` (retires older bundles to Trash via `script/retire_old_bundles.py`). Package the shared web/macOS frontend with `./apps/web/build.sh --target web` (or `--target macos`).
8. Backups (CL-704): hourly incremental generations (2 h alert), daily PG 19 incremental / weekly full bases, standby-only `pg_dump`, weekly idle scrub ([architecture](../../../docs/server/architecture.md), Fleet `stacks/checklist/README.md`). Never `pg_dump` primary.
9. To diagnose web reads, logs or the database, use [diagnose](diagnose.md).
10. Record the rollout and the web state in your host deployment log (on Nalgrove, `/evidence/nalgrove/`; host-specific stack commands live in Fleet's `stacks/checklist/README.md`).
