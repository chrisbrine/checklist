# Setup and connection

Full setup and deployment details live in `docs/project-setup.md`.

## Live MCP writes and four distinct steps

- **Omit `command_id` on new MCP writes** (`project_create`, `triage_orchestrate`, `session_attach_task`, `work_claim`, etc.) so the broker obtains a server-issued ID; client UUIDs fail with `COMMAND_ADMISSION_REQUIRED`.
- **Lost reply or unknown outcome**: call `command_status` for the original `project_id` (for enrolled `project_create`, pass your own enrolled `project_id`) and reuse the original `command_id` only with identical arguments. Never issue a second fresh `project_create` (creates a duplicate).
- **Create, bind, attach, and claim are four separate steps**:
  1. **Create (`project_create`)**: check `project_resolve` (no args; `workspace_path`/`root_path` refused) and `project_list` first so you never duplicate or guess on `ambiguous`/`unregistered`. Enrolled workers pass `name` (optional `key_prefix`, `icon`, `accent`), omitting `command_id`, `project_id`, `root_path` (CL-585), and continue only if `caller_access: true`. Creation binds no folder, attaches no conversation, claims no work.
  2. **Bind (`project_workspace_bind`)**: explicit authorized step after creation. From `/workspaces/<slug>`, pass `{"project_id":"<uuid>"}` (no `command_id`; idempotent for same folder/project, refuses conflicts/revocations, CL-586). It lasts over a recreated container and a restart (CL-1027); then start a new conversation there. A `folder_binding` block or `FOLDER_BINDING_LOST` says what to do. A folder keeps its project; for another one, bind a new folder. On Mac, requires an owner-verified workspace. Reject writable-root overlap; relink moved roots instead of duplicating.
  3. **Attach (`session_attach_task`)**: pass `{"project_id","task_id"}` (omit `command_id`). Links context only; binds no folder and leaves claims/assignment unchanged.
  4. **Claim (`work_claim`)**: read `task_context`, then claim before exploring with `project_id`, `task_id`, current `expected_revision` (omit `command_id`).

## Pre-enrollment and legacy CLI routes

- **Pre-enrollment (`project_setup_required`) and local bundled CLI (`checklist call`)** are separate from enrolled server MCP writes: follow only the running host's discovered schema. On a local-mode Mac host in an unregistered folder, verified Codex/Claude sessions discover `service_info` and pre-enrollment `project_create`, enrolling atomically without restart. Never select another project, invent a workspace, or fall back to the Checklist repo.

## Work model, Epics, resumed sessions & handoffs

- One work model per project (no per-project edit): the orchestrator holds the Triage and gets its messages; each thread claims its ticket and gets its messages (`docs/triage-orchestrators.md`). Add mid-pass tickets via `task_create` `triage_id` or `group_membership`, or say why not. Never pre-create Epics/Triages; delete an empty Epic via `epic_delete`.
- **Resumed sessions**: read `service_info` `native_recovery`, then `task_context`, and reclaim eligible tickets. Rebind a recovering Triage via `triage_orchestrate` `action=resume` + `reason`, then page `checkpoint`. `TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED` on your own Triage: run its `recovery.next_action` (resume), then retry. A new session ID for the same conversation gets `TRIAGE_ORCHESTRATED`: use `action=takeover` + `reason`. Respect `NATIVE_CLOSURE_PENDING`, `NATIVE_SESSION_MISMATCH`, `CONNECTION_REVOKED`.
- **Handoffs**: never treat an unsent composer draft, copied prompt, or opened app as a running session, attached conversation, or claim; report ambiguous projects, changed revisions, and unavailable native routes honestly. Personal-assistant integration (CL-3/CL-22) is cancelled.

## Worker skill delivery and drift

- `service_info` `worker_skill` reports skill version, host status, and recovery command. In a container, run `python3 /workspaces/checklist/script/install_skill.py --status` (`--apply` updates copies via Trash and keeps local edits).
