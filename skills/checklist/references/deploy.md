# Deploy Checklist on Nalgrove

A server deploy is a coordinated rollout. It is finished only when Checklist web is open again.

1. Deploy only a reviewed `origin/main` tip, as the release owner or with the owner's go-ahead.
2. `/shared/bin/checklist-deploy <40-char sha> --wait` builds and switches the native server. Every switch also closes the browser gate. The tool still reports `succeeded` while Checklist web shows only the maintenance site.
3. Check the web as root on Nalgrove: `cd /opt/fleet && bash stacks/checklist/manage.sh web-status`. The deploy is done only at `web=open release=<sha> readiness=ready`.
4. Reopen with `manage.sh web-open <web_release_sha256>`, taking the SHA from `checklist-deploy status`. It needs a root-owned 0400 qualification record at `/srv/appdata/checklist/web-qualification/<sha>.json`, with each evidence file stored by its SHA-256 in `evidence/` (0400).
   - Carry earlier evidence only for parts that are byte-identical. Compare the gateway, assets, Caddy files, gateway settings, profiles and edge image in `web-releases/<sha>/`.
   - Record fresh `native_controls` and `protected_copy` evidence for the new native build. State what you did not run. Never copy a native check you did not run.
5. Each deploy re-points the gateway image tag, so the release that was open before cannot be reopened afterwards. Qualify and open the newly staged release.
6. Record the rollout and the web state in `/evidence/nalgrove/`. References: Fleet `stacks/checklist/README.md`, `/evidence/nalgrove/2026-12-13-nalgrove-cl-581-rollout.md` and `/evidence/nalgrove/2026-12-13-nalgrove-checklist-web-reopen-after-cl585-deploy.md`.
