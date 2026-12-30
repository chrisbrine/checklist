import {action, field, required, revision} from "./owner-dialog.js";
import {projectField} from "./owner-ticket-forms.js";

const provider = required("provider_id", "Provider", ["github", "gitea", "sentry"]);
const connection = required("connection_id", "Connection ID");
const display = field("account_display", "Account name");
const globalAction = {global: true};

async function connect(work, {secret_payload, ...args}) {
  if (secret_payload) {
    const {provider_id, host, setup_method} = args;
    const method_kind = setup_method === "app_flow" ? "app_flow_code" : "token";
    const staged = await work.send("integration_credential_stage", null, {provider_id, host, secret_payload, method_kind}, {});
    if (!staged.result.credential_handle) throw new Error("No credential was staged.");
    args.credential_handle = staged.result.credential_handle;
  }
  return work.send("integration_connect", null, args);
}

function accounts() {
  return [
    action("Connect account", "integration_connect", [provider, display, field("host", "Host", "url"),
      required("setup_method", "Method", ["token", "app_flow", "vault_reference"]),
      field("secret_payload", "Token or app code", "password"), field("vault_secret_name", "Vault secret name")],
    undefined, {run: connect}),
    action("Start app setup", "integration_app_flow_start", [provider, field("organization", "Organization"),
      required("redirect_url", "Return URL", "url")], args => ({...args, state: crypto.randomUUID()}),
    {global: true, http: {}, show: receipt => receipt.result}),
    action("Edit account", "integration_connection_edit", [connection, revision(), display,
      field("vault_secret_name", "Vault secret name"), field("validate_only", "Validate only", "checkbox")], undefined, globalAction),
    action("Disconnect account", "integration_disconnect", [connection, revision()], undefined, globalAction),
  ];
}

const scoped = ({project, ...args}) => args;

function linkOptions() {
  return [field("epic_mode", "Epic", ["create_on_first_item", "existing"]), field("epic_id", "Existing Epic"),
    field("start_mode", "Import", ["all_open", "only_new"]), field("per_run_cap", "Items per check", "number", 25),
    field("filters", "Filters", "json"), field("activity_notes_enabled", "Activity notes", "checkbox", true),
    field("enable_webhook", "Enable webhook", "checkbox"), field("write_back_config", "Write-back settings", "json")];
}

function editFields(link) {
  const current = {...link, enable_webhook: link.has_webhook_secret};
  return linkOptions().filter(f => !(f.name === "start_mode" && link.start_mode_locked))
    .map(f => ({...f, value: current[f.name]}));
}

async function editLink(work, {link_id}, project_id) {
  const {links} = await work.readOwner("integration_list", {project_id});
  const link = links.find(row => row.id === link_id && row.project_id === project_id);
  if (!link || link.removed_at || !Number.isSafeInteger(link.revision)) throw new Error("This link is no longer available.");
  const fields = editFields(link);
  return action("Save link", "integration_link_edit", fields, values => {
    const changes = fields.filter(({name, value}) => Object.hasOwn(values, name) &&
      JSON.stringify(values[name]) !== JSON.stringify(value));
    if (!changes.length) throw new Error("Change a setting before saving.");
    const patch = Object.fromEntries(changes.map(({name}) => [name, values[name]]));
    return {link_id, expected_revision: link.revision, ...patch};
  }, {hint: link.scope_display || link.external_scope});
}

export function integrationForms(app, selected) {
  const project = projectField(app, selected);
  const link = [project, required("link_id", "Link ID"), revision()];
  return [
    ...accounts(),
    action("Link project", "integration_link_create", [project, connection, required("external_scope", "Repository or project"),
      field("scope_display", "Display name"), ...linkOptions()], scoped),
    action("Edit link", "integration_link_edit", link.slice(0, 2), scoped, {next: editLink}),
    action("Remove link", "integration_link_remove", link, scoped),
    action("Check project now", "integration_check_start", [project], () => ({scope: "project"})),
    action("Check all now", "integration_check_start", [], () => ({scope: "global"}), globalAction),
    action("Save check schedule", "integration_settings_save", [revision(),
      {...field("integration_check_interval_hours", "Hours between checks (blank turns off)", "number"), min: 0.1, max: 720, step: "any"}],
    args => ({...args, integration_check_interval_hours: args.integration_check_interval_hours ?? null}), globalAction),
  ];
}
