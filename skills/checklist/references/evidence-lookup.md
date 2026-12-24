# Evidence and shared-memory lookup

Check Checklist-scoped records first, then run bounded observation-level shared-memory lookup. Never widen project access to unrelated projects or host-only topics.

## 1. Checklist lookup recipe

1. **Checklist MCP first (authoritative scope)**: read `task_context`, `history_list`, and `attachment_list` for the exact project and ticket (`KEY-123`). Read managed bytes via `attachment_read`, and place attempt outputs in `evidence_workspace` (`evidence_dir`, never `scratch_dir`; see [work](work.md) and [reports](reports.md)).
2. **Observation-level shared-memory lookup**: run `scripts/evidence_memory_lookup.py` scoped to your project instead of fetching a full project entity:

```sh
python3 scripts/evidence_memory_lookup.py \
  --project Checklist --ticket KEY-123 --limit 5
```

   - Returns bounded excerpts (`--max-excerpt-chars`, default 280) centered on matching text, parsed timestamps (`newest` first; undated matches after dated), and extracted `/evidence/<topic>/...` links.
   - Paginate with `--cursor <next_cursor>`; keyset cursors bind to query, project scope, and order so concurrent appends do not duplicate or skip items.
   - Links on the returned page are checked inside `--evidence-root` (default `/evidence`) and marked `valid`, `missing`, `stale`, `invalid`, or `unchecked` (`--no-check-evidence`) without failing the query.
   - Scope isolation is strict: `--project <Project>` excludes unrelated entities and redacts secrets and out-of-scope `/evidence/<other>/` paths. Pass `--allow-evidence-topic nalgrove` only when host diagnostics ([diagnose](diagnose.md)) are in scope.
   - Preserve whole-entity compatibility with `--mode whole_entity` (add `--raw-mcp` for plain `{"entities", "relations"}`, still scoped and redacted).
3. **Scoped `/evidence/<topic>/` files**: open only verified in-scope paths returned above, or list `/evidence/<topic>/` (`YYYY-MM-DD-<host>-<slug>.md`) when memory has no match.

## 2. Fallback on older memory providers

Upstream `@modelcontextprotocol/server-memory` (verified on v2.2.4) exposes `search_nodes` and `open_nodes` where `observationLimit` returns the **first N observations in insertion order**, not the matching observations. A late match inside a large entity is missed by `observationLimit=2`, while omitting it returns every observation.

When only an older provider is available:
1. Call `memory` MCP `search_nodes` with `{"query": "<Project>", "observationLimit": 0}` to confirm exact in-scope entity names without reading unrelated projects.
2. Prefer `scripts/evidence_memory_lookup.py` on the local store (`--input /evidence/memory.jsonl --project <Project> --ticket KEY-123`).
3. In an MCP-only environment, call `memory` MCP `open_nodes` with `{"names": ["<Project>"]}` for that single project entity and pipe its JSON into `scripts/evidence_memory_lookup.py --input - --project <Project> --ticket KEY-123`, or inspect `/evidence/<topic>/` directly.

## 3. Verified behavior vs proposed external work

| Component | Owner | Status |
| --- | --- | --- |
| Scoped ticket/attachment tools and `scripts/evidence_memory_lookup.py` | Checklist repo | **Verified**: bounded matching excerpts, newest-first keyset paging, staleness checks, secret/scope isolation, and whole-entity compatibility |
| Shared memory MCP (`stacks/ai-agents/shared/mcp.json`, `@modelcontextprotocol/server-memory`) | `EmuWTF/fleet` maintainers | **Proposed external work**: server-side matching-observation search, newest-first sort, bounded excerpts, and cursor paging keeping `open_nodes` compatibility |
| Shared skill `stacks/ai-agents/shared/skills/common/evidence-log/SKILL.md` | `EmuWTF/fleet` maintainers | **Proposed external work**: guide agents to observation-level retrieval instead of `observationLimit=2` while preserving project boundaries |

Do not widen project access or treat proposed `EmuWTF/fleet` work as deployed until verified on the host.
