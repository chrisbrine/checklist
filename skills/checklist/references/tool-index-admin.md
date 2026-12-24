# Admin: projects, policy, taxonomy and workspace binding

Generated from maintained catalog (`Admin`, 19 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `policy_apply` | `project_id`, `expected_revision`, `reason` | Apply complete project rules | [coordinate-policy](coordinate-policy.md) |
| `policy_get` | `project_id` | Read the project policy | [coordinate-policy](coordinate-policy.md) |
| `policy_preview` | `project_id`, `policy` | Return the impact snapshot and digest of a complete candidate | [coordinate-policy](coordinate-policy.md) |
| `policy_propose` | `project_id`, `policy` | Validate and save a complete policy proposal | [coordinate-policy](coordinate-policy.md) |
| `project_archive` | `project_id`, `expected_revision` | Archive or restore a project at its expected_revision | [administration](administration.md) |
| `project_create` | `name` | Create a project with agent provenance | [setup](setup.md) |
| `project_edit` | `project_id`, `expected_revision` | Edit a project's identity, presentation, brief or pinned | [administration](administration.md) |
| `project_icon_clear` | `project_id`, `expected_revision` | Remove the project icon at the current project revision | [administration](administration.md) |
| `project_icon_import` | `project_id`, `expected_revision` | Set the project icon from a still PNG, JPEG or WebP up to 5 MiB | [administration](administration.md) |
| `project_settings_get` | `project_id` | Read a project's identity, capture and presentation defaults | [administration](administration.md) |
| `project_settings_save` | `project_id`, `expected_revision` | Save project settings atomically at expected_revision | [administration](administration.md) |
| `project_workspace_bind` | `project_id` | Bind this conversation's top-level /workspaces folder | [setup](setup.md) |
| `relation_import` | `project_id`, `expected_revision` | Import up to 200 relations and 200 aliases | [administration](administration.md) |
| `status_create` | `project_id`, `name` | Create a project status | [administration](administration.md) |
| `status_edit` | `project_id`, `expected_revision`, `status_id` | Edit a status: name, color or sort order | [administration](administration.md) |
| `status_retire` | `project_id`, `expected_revision`, `status_id` | Retire a status | [administration](administration.md) |
| `tag_create` | `project_id`, `name` | Create a project tag with name, color and sort_order | [administration](administration.md) |
| `tag_edit` | `project_id`, `expected_revision`, `tag_id` | Edit a tag's name, color or sort order | [administration](administration.md) |
| `tag_retire` | `project_id`, `expected_revision`, `tag_id` | Retire a tag | [administration](administration.md) |
