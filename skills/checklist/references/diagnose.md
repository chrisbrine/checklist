# Diagnose Checklist on Nalgrove

Use this route first when Checklist web or data misbehaves (CL-692). Every command is root-local and read-only. Run it as root on Nalgrove, through the computers MCP `run` with `root: true`. Full detail is in the Diagnostics section of Fleet `stacks/checklist/README.md`.

1. Run `sudo /opt/fleet/stacks/checklist/diagnose.sh web-probe`. It signs in as the read-only `checklist-probe` account and makes a real browser read. It prints one line per hop with its time:
   - `vault`, then `authelia` (first factor and TOTP);
   - `edge-session` (edge, Authelia forward auth and gateway session);
   - `gateway-upstream` (the gateway's credential and TLS to the server);
   - `bootstrap`, `tickets` and `epics` (server reads);
   - `sign-out`.

   The run ends with `RESULT up` or `RESULT down <hop> <reason>`. A slow read shows as `FAIL <hop> timeout after N ms`. The probe never prints a credential, cookie, token or name.
2. Read the logs with `diagnose.sh logs 30m`:
   - The edge logs one line per request: route label, status, duration and sizes.
   - The gateway logs one receipt per request: route, caller, status, elapsed time, bytes and correlation ID.
   - The server logs each refused, failed or slow browser request with route, status, refusal code and SQLSTATE. For example, `57014` is a statement timeout.

   Retention is bounded by Docker's `local` driver. No log holds query strings, cookies, tokens or ticket text.
3. Inspect the database read-only:
   - `diagnose.sh db-inspect` gives `psql` on `checklist` as `pg_read_all_data` in read-only transactions.
   - `diagnose.sh db-inspect --stats` gives `pg_stat_activity`, `pg_locks` and `pg_stat_statements`, as `pg_monitor`.

   Pipe a single query in on stdin. Never `RESET ROLE` or turn `transaction_read_only` off. Run `EXPLAIN (ANALYZE)` only for a bounded read you have planned, never in a loop.
4. Kuma's push monitor "Checklist web read" gets this probe every minute from `checklist-web-probe.timer`. It alerts through the default ntfy notification. A down beat names the failing hop.
5. Record what you found in `/evidence/checklist/` with the hop lines and log excerpts. Never record a value from the vault.
