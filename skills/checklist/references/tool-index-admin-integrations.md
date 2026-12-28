# Admin: integration accounts, links and schedule

Generated from maintained catalog (`Admin`, 11 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `integration_connect` | `provider_id`, `setup_method` | Connect an external provider account using vault_secret_name | [external-intake](external-intake.md) |
| `integration_connection_edit` | `connection_id`, `expected_revision` | Rotate a connected account credential via credential_handle | [external-intake](external-intake.md) |
| `integration_disconnect` | `connection_id`, `expected_revision` | Revoke an external provider connection | [external-intake](external-intake.md) |
| `integration_link_create` | `project_id`, `connection_id`, `external_scope` | Link one external repository or project scope to a Checklist | [external-intake](external-intake.md) |
| `integration_link_edit` | `project_id`, `expected_revision`, `link_id` | Edit mutable integration link settings at expected_revision | [external-intake](external-intake.md) |
| `integration_link_preview` | `project_id`, `connection_id`, `external_scope` | Dry-run count of matching open external items | [external-intake](external-intake.md) |
| `integration_link_remove` | `project_id`, `expected_revision`, `link_id` | Soft-remove a project integration link | [external-intake](external-intake.md) |
| `integration_providers` | — | List compiled-in external integration provider manifests | [external-intake](external-intake.md) |
| `integration_scopes_list` | `connection_id` | List external repositories or projects visible to a connection | [external-intake](external-intake.md) |
| `integration_settings_save` | `expected_revision` | Update the installation-wide automatic integration check | [external-intake](external-intake.md) |
| `integration_writeback_done` | `project_id`, `current_manifest_id`, `expected_revision`, `external_item_id`, `link_id`, `task_id` | Queue missed Done write-back for one linked open issue | [external-intake](external-intake.md) |
