# Work: external items and integration checks

Generated from maintained catalog (`Work`, 6 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `external_item_get` | `project_id` | Read a stored external item snapshot or fetch the latest | [external-intake](external-intake.md) |
| `external_item_link` | `project_id`, `external_id`, `provider_id`, `task_id` | Attach an existing Checklist ticket to an external issue | [external-intake](external-intake.md) |
| `external_item_unlink` | `project_id`, `task_id` | Unlink an external item | [external-intake](external-intake.md) |
| `integration_check_start` | `scope` | Start or join an external integration check run and return | [external-intake](external-intake.md) |
| `integration_list` | — | List visible external provider connections and project-scoped | [external-intake](external-intake.md) |
| `integration_status` | — | Read automatic check interval, settings_revision, active | [external-intake](external-intake.md) |
