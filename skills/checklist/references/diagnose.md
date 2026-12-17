# Diagnose Checklist on Nalgrove

Use this route first when Checklist web or data misbehaves (CL-692). Every command is root-local and read-only. Run it as root on Nalgrove, through the computers MCP `run` with `root: true`. Full detail is in the Diagnostics section of Fleet `stacks/checklist/README.md`.

1. Run `sudo /opt/fleet/stacks/checklist/diagnose.sh web-probe`. It sends an unauthenticated `GET /healthz` to the Checklist web edge (`:8444`) with no login, cookie or vault read. The edge rewrites `/healthz` to the gateway's `/_health/ready`, which checks the gateway's upstream credential/TLS and a live server read and returns `204 No Content`.
   - For a manual signed-in check through Authelia as `checklist-probe`, run `diagnose.sh web-probe --signed-in` (hops: `vault`, `authelia`, `edge-session`, `gateway-upstream`, `bootstrap`, `tickets`, `epics`, `sign-out`).

   The run ends with `RESULT up` or `RESULT down <hop> <reason>`. A slow read shows as `FAIL <hop> timeout after N ms`. The probe never prints a credential, cookie, token or name.
2. Read the logs with `diagnose.sh logs 30m`:
   - The edge logs one line per request: route label, status, duration and sizes.
   - The gateway logs one receipt per request: route, caller, status, elapsed time, bytes and correlation ID.
   - The server logs each refused, failed or slow browser request with route, status, refusal code and SQLSTATE. For example, `57014` is a statement timeout.

   Retention is bounded by Docker's `local` driver. No log holds query strings, cookies, tokens or ticket text.
3. Inspect the database read-only:
   - `diagnose.sh db-inspect` gives `psql` on `checklist`.
   - `diagnose.sh db-inspect --stats` gives `psql` on `postgres`, for `pg_stat_activity`, `pg_locks` and `pg_stat_statements` (normalized statements, no values).
   - Both sign in as `checklist_inspect`. It is no superuser, holds no write privilege and can set no other role, so `SET ROLE`, `RESET ROLE`, `SET SESSION AUTHORIZATION` or `BEGIN READ WRITE` cannot make it write.
   - The command checks the login first and refuses when it is not verified. Only `manage.sh start`, in a deploy window, sets it up; never set it up by hand.

   Pipe a single query in on stdin; psql stops at the first error. Never take an advisory lock: the server's startup and backup guards use them. Never select from `pg_authid`: it holds the roles' password verifiers. Run `EXPLAIN (ANALYZE)` only for a bounded read you have planned, never in a loop.
4. Kuma's push monitor "Checklist web read" gets the unauthenticated `/healthz` probe every minute from `checklist-web-probe.timer` (`web-probe --push`). It alerts through the default ntfy notification. A down beat names the failing hop. A deploy holds the monitor paused while it has the web closed. The hold ends about a minute after 30 minutes, even across a reboot.
5. Record what you found in `/evidence/checklist/` with the hop lines and log excerpts. Never record a value from the vault.
