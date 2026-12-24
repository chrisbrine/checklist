# Coordination: Triages, Epics, relations and taxonomy

Generated from maintained catalog (`Coordination`, 15 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `epic_create` | `project_id`, `name` | Create an Epic with name and optional brief | [coordinate-epics](coordinate-epics.md) |
| `epic_delete` | `project_id`, `epic_id`, `expected_revision` | Delete a mistaken Epic | [coordinate-epics](coordinate-epics.md) |
| `epic_edit` | `project_id`, `expected_revision` | Edit an Epic's name, brief or archived state | [coordinate-epics](coordinate-epics.md) |
| `epic_list` | `project_id` | List the project's Epics with IDs, keys and names | [coordinate-epics](coordinate-epics.md) |
| `group_membership` | `project_id`, `expected_revision`, `group_id`, `task_id` | Add, remove or move one ticket in a group | [orchestration](orchestration.md) |
| `relation_list` | `project_id` | List the project's ticket relations, or one ticket's | [administration](administration.md) |
| `taxonomy_get` | `project_id` | Read the project's current statuses and tags | [administration](administration.md) |
| `triage_create` | `project_id`, `name` | Create a Triage with name and optional purpose | [orchestration](orchestration.md) |
| `triage_edit` | `project_id`, `expected_revision` | Edit a Triage's name, purpose or archived state | [orchestration](orchestration.md) |
| `triage_list` | `project_id` | List unarchived Triages by default | [orchestration](orchestration.md) |
| `triage_orchestrate` | `project_id`, `action` | Hold one Triage as its orchestrator | [orchestration](orchestration.md) |
| `triage_outcome` | `project_id`, `triage_id` | Read one authoritative outcome summary | [orchestration](orchestration.md) |
| `triage_overview` | `project_id`, `triage_id` | Read one compact, consistent actionable overview of a selected | [orchestration](orchestration.md) |
| `triage_parallel_suggest` | `project_id`, `triage_id` | Read-only parallel work suggestion for one Triage | [orchestration](orchestration.md) |
| `triage_transition` | `project_id`, `expected_member_revisions`, `expected_revision` | Apply one status to every current member of a Triage at once | [orchestration](orchestration.md) |
