const nameOf = check => check.name || check.label;
const checks = manifest => manifest?.evidence?.checks ?? [];
const acceptance = manifest => manifest?.evidence?.acceptance_evidence ?? [];

function references(manifest, kind) {
  return acceptance(manifest).flatMap(row => (row.evidence_refs ?? [])
    .filter(ref => ref.kind === kind).map(ref => ({item: row.item, ref})));
}

function carrySource({item, ref}, before) {
  if (!before || ref.target !== before.id || ref.producer !== before.author_principal ||
      !ref.sha256 || ref.sha256 !== before.digest) return;
  const names = references(before, "check").filter(row => row.item === item).map(row => row.ref.name);
  const name = ref.check_name ?? names[0];
  if (names.length !== 1 || names[0] !== name) return;
  const matches = checks(before).filter(check => nameOf(check) === name);
  if (name && matches.length === 1 && matches[0].result === "passed") return name;
}

function requiredChecks(before, current, previous) {
  const reasons = new Map();
  for (const check of [...checks(before), ...(previous?.checks ?? [])]) {
    if (check.result !== "passed") reasons.set(nameOf(check), check.result || "inconclusive");
  }
  if (previous?.check) reasons.set(previous.check, previous.verdict);
  for (const check of checks(current)) {
    const old = checks(before).find(row => nameOf(row) === nameOf(check));
    if (old && old.label !== check.label) reasons.set(nameOf(check), "parameters changed");
  }
  return reasons;
}

function reportedCarries(before, current, needed, checksHere, limitations) {
  const carries = [];
  for (const row of references(current, "carried")) {
    const name = carrySource(row, before);
    const conflict = checksHere.some(check => nameOf(check) === name);
    const reason = !name ? "Original pass unavailable or mismatched" :
      needed.get(name) || (conflict && "Also listed on this target") ||
      (limitations.length && "Check limitations") || "Original pass matches. Verify applicability independently.";
    carries.push({...row, name, reason});
  }
  return carries;
}

function fixtures(manifest, item) {
  return references(manifest, "attachment").filter(row => row.item === item).map(row => row.ref.sha256).sort().join(",");
}

function outcome(rows, name) {
  const matches = rows.filter(row => nameOf(row) === name);
  if (matches.some(row => row.result === "failed")) return "failed";
  if (matches.length > 1) return "ambiguous";
  return matches[0]?.result;
}

export function coverage(before, current, previous, target, scopeChanged) {
  const needed = requiredChecks(before, current, previous);
  const submitted = checks(current), reviewed = target.checks ?? [];
  const limitations = [];
  if (!current.evidence?.acceptance_evidence?.length) limitations.push("Acceptance proof unavailable.");
  if (scopeChanged) {
    for (const check of [...checks(before), ...(previous?.checks ?? [])]) {
      needed.set(nameOf(check), "scope changed");
    }
  }
  for (const {item, limitation} of acceptance(current)) {
    if (limitation) limitations.push("Item " + (Number(item) + 1) + " · " + limitation);
  }
  for (const {item, ref} of references(before, "check")) {
    if (fixtures(before, item) !== fixtures(current, item)) needed.set(ref.name, "attachment changed");
  }
  const carries = reportedCarries(before, current, needed, [...submitted, ...reviewed], limitations);
  const reruns = [...needed].map(([name, reason]) => ({
    name, reason, previousSubmitted: outcome(checks(before), name),
    previousIndependent: outcome(previous?.checks ?? [], name),
    submitted: outcome(submitted, name), independent: outcome(reviewed, name),
  }));
  return {submitted, reviewed, reruns, carries, limitations};
}
