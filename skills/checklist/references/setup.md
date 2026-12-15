# Setup and connection

Full setup and deployment details live in `docs/project-setup.md` in the repository.

## Live MCP writes and four distinct steps

- **Omit `command_id` on every fresh live MCP write** (`project_create`, `triage_orchestrate`, `session_attach_task`, `work_claim`, etc.) so the broker obtains a server-issued ID; client UUIDs fail with `COMMAND_ADMISSION_REQUIRED`.
- **Lost reply or unknown outcome**: call `command_status` for the original `project_id` (for enrolled `project_create`, pass the caller's own enrolled `project_id`) and reuse the original `command_id` only with identical arguments. Never issue a second fresh `project_create`, which creates a duplicate project.
- **Create, bind, attach, and claim are four separate steps**:
  1. **Create project (`project_create`)**: check `project_resolve` (no arguments; `workspace_path`/`root_path` are refused) and `project_list` first so you do not duplicate a project or guess on an `ambiguous`/`unregistered` result. Enrolled workers pass `name` (optional `key_prefix`, `icon`, `accent`), omitting `command_id`, `project_id`, and `root_path` (CL-585), and continue only if `caller_access: true`. Creation binds no folder, attaches no conversation, and claims no work.
  2. **Bind folder (`project_workspace_bind`)**: explicit authorized step after creation. From `/workspaces/<slug>`, pass only `{"project_id":"<uuid>"}` (no `command_id`; idempotent for the same folder/project, refuses conflicts/revocations, CL-586). On Mac, folder binding requires an owner-verified workspace. Reject writable-root overlap; relink moved roots instead of duplicating projects.
  3. **Attach conversation (`session_attach_task`)**: pass `{"project_id","task_id"}` (omit `command_id`). Links context only; binds no folder and leaves claims/assignment unchanged.
  4. **Claim work (`work_claim`)**: read `task_context`, project brief/decisions, and effective policy, then claim with `project_id`, `task_id`, and current `expected_revision` (omit `command_id`).

## Scoped older CLI and pre-enrollment host routes

- **Pre-enrollment limited start (`project_setup_required`) and local-mode bundled CLI (`checklist call`)** are separate from enrolled server-mode MCP writes: follow only the running host's discovered schema. On a local-mode Mac host in an unregistered folder, verified Codex/Claude conversations discover `service_info` and pre-enrollment `project_create`, enrolling the worker atomically without restart. Never select another project, invent a workspace, or fall back to the Checklist app repo.

## Work model, Epics, resumed sessions, and handoff honesty

- Every project uses one work model, with no per-project edit: the orchestrator holds the Triage and gets all of its messages; each thread claims its own ticket and gets that ticket's messages. See the Triage orchestrator contract (`docs/triage-orchestrators.md` in the repository). An orchestrator adds a ticket that it creates during a pass, with `task_create` `triage_id` or `group_membership`, or says why not. Never pre-create Epics or Triages; delete an empty Epic with `epic_delete` rather than archiving it.
- **Resumed sessions**: read `service_info` `native_recovery`, then `task_context`, and reclaim eligible tickets. Rebind a recovering Triage via `triage_orchestrate` `action=resume` with a `reason` (omit `command_id`), then page `checkpoint`. Respect `NATIVE_CLOSURE_PENDING`, `NATIVE_SESSION_MISMATCH`, and `CONNECTION_REVOKED`.
- **Handoffs and composers**: never treat an unsent composer draft, copied prompt, or opened app as a running session, attached conversation, or claim; report ambiguous projects, changed revisions, and unavailable native routes honestly. Personal-assistant integration (CL-3/CL-22) is cancelled.

## Worker skill delivery and drift

- `service_info` `worker_skill` reports the skill version, each host's status and one recovery command. In a container, run `python3 /workspaces/checklist/script/install_skill.py --status` from any folder. `--apply` updates copies through the Trash and keeps local edits.
