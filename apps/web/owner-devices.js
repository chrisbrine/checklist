import {action, field, required} from "./owner-dialog.js";

import {enrollmentForms, validateCapabilities, validateMachine} from "./agents-enrollment.js";

const issuer = required("issuer_id", "Issuer ID");
const target = [issuer, required("fingerprint", "Key fingerprint")];

function enroll(machine) {
  const method = machine ? "enroll_machine" : "enroll_owner";
  const fields = machine ? [...target, required("providers", "Providers", "list"),
    required("workspaces", "Workspace grants", "json", []), field("host", "Machine host", "json"),
    field("all_projects", "All projects", "checkbox")] : target;
  const purpose = machine ? "machine_enroll" : "additional_owner";
  return action(machine ? "Enroll machine" : "Add owner device", method, fields,
    ({providers, workspaces, host, all_projects, ...keys}) => ({
      purpose, target: {...keys, purpose: machine ? "machine_attestation" : "owner_signing"},
      ...(machine ? {machine: {providers, workspaces, host, all_projects}} : {}),
    }),
    {global: true, http: {}, show: result => result.result,
      run(work, args) {
        if (machine) validateMachine(args.machine);
        return work.send(method, null, args, {});
      }});
}

function manage(label, method, fields, key = "issuer_id") {
  return action(label, method, [issuer, ...fields], undefined, {
    run: (work, {issuer_id, ...args}, project) => {
      if (method === "issuer_grants") validateCapabilities(args.capabilities, true);
      return work.send(method, method === "revoke_grant" ? project : null, args, {[key]: issuer_id});
    },
  });
}

export function deviceForms() {
  return [
    enroll(false), enroll(true), ...enrollmentForms(),
    manage("Change issuer grants", "issuer_grants", [required("capabilities", "Capabilities", "list"),
      field("all_projects", "All projects", "checkbox")]),
    manage("Revoke project access", "revoke_grant", []),
    manage("Revoke issuer", "revoke_issuer", [], "id"),
    action("Rename computer", "rename_computer", [required("computer_id", "Computer ID"), required("name", "Name")],
      undefined, {run: (work, {computer_id, name}) => work.send("rename_computer", null, {name}, {computer_id})}),
    action("Approve key rotation", "approve_key", [issuer, required("fingerprint", "Fingerprint"),
      required("generation", "Generation"), required("purpose", "Key type", ["owner_signing", "owner_transport", "machine_attestation"])],
    undefined, {run: (work, target) => work.send("approve_key", null, {target,
      purpose: target.purpose === "machine_attestation" ? "machine_key_rotation" : "owner_key_rotation"}, {id: target.issuer_id})}),
  ];
}
