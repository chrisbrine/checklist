import {el, note} from "./dom.js";

// Detail projects only text and an ID (the one-based position for an unnamed
// criterion). The write replaces the whole list, including proof requirements.
const refresh = "Could not verify acceptance requirements. Refresh the ticket before saving.";

function matches(item, index, projected) {
  const text = typeof item === "string" ? item : item?.text;
  const id = item?.id ?? String(index + 1);
  return typeof text === "string" && text === projected[index]?.text && id === projected[index].id;
}

async function originals(work, project_id, {task_id, expected_revision}, projected) {
  const context = await work.readOwner("task_context", {project_id, task_id}).catch(() => null);
  const task = context?.task;
  if (context?.project_id !== project_id || task?.project_id !== project_id || task.id !== task_id ||
      task.revision !== expected_revision || !Array.isArray(task.acceptance) ||
      task.acceptance.length !== projected.length || !task.acceptance.every((row, i) => matches(row, i, projected))) {
    throw new Error(refresh);
  }
  return task.acceptance;
}

const wording = row => (row.text ?? row).trim();
const revised = (row, text) => typeof row === "string" ? text : {...row, text};

// Preserve identity for an in-place correction. If several rows change, match
// existing lines only when no replacement or duplicate removal is ambiguous.
function automatic(items, original) {
  const before = original.map(wording);
  if (before.some(text => /[\r\n]/.test(text))) throw new Error("This list contains a multiline criterion. Keep the original criteria intact.");
  if (items.length === before.length && items.filter((text, i) => text !== before[i]).length === 1) {
    return items.map((text, i) => text === before[i] ? original[i] : revised(original[i], text));
  }
  const unused = new Set(original.keys());
  const result = items.map(text => {
    const index = before.findIndex((line, i) => line === text && unused.has(i));
    if (index === -1) return null;
    unused.delete(index);
    return original[index];
  });
  if ([...unused].some(i => items.includes(before[i]))) return;
  if (unused.size && result.includes(null)) return;
  return result.map((row, i) => row ?? items[i]);
}

function mapping(panel, items, original) {
  const choices = items.map((text, i) => {
    const picker = el("select", {}, new Option("Choose an original or add a new criterion", ""), new Option("New criterion", "new"));
    original.forEach((row, index) => {
      const label = [String(index + 1) + ". " + wording(row), row.id, row.required_proof?.join(", "), row.required_council];
      picker.add(new Option(label.filter(Boolean).join(" · "), String(index)));
    });
    panel.append(el("label", {className: "owner-field"}, String(i + 1) + ". " + text, picker));
    return picker;
  });
  const remove = el("input", {attrs: {type: "checkbox"}});
  panel.append(el("label", {className: "owner-check"}, remove, "Remove unselected originals and their requirements"));
  return () => {
    const used = new Set();
    const result = choices.map(({value}, index) => {
      if (!value || used.has(value)) throw new Error("Choose a distinct original for each edit or mark it as new.");
      if (value === "new") return items[index];
      used.add(value);
      return revised(original[value], items[index]);
    });
    if (used.size < original.length && !remove.checked) throw new Error("Confirm removal of unselected criteria first.");
    return result;
  };
}

function criterionChoices(input) {
  const panel = el("div");
  input.closest("label").after(panel);
  let read, key;
  const clear = () => { panel.replaceChildren(); read = key = null; };
  input.addEventListener("input", clear);
  input.form.addEventListener("checklist:restored", clear);
  return (items, original) => {
    const current = JSON.stringify([items, original]);
    if (read && key === current) return read();
    clear();
    const result = automatic(items, original);
    if (result) return result;
    panel.append(note("Match each line to keep its original proof and council requirements.", "hint"));
    read = mapping(panel, items, original);
    key = current;
    throw new Error("Choose which duplicate or edited criteria to keep before saving.");
  };
}

export function withCriteria(spec, projected) {
  let preserve;
  return {...spec,
    prepare(form, ...rest) {
      spec.prepare?.(form, ...rest);
      preserve = criterionChoices(form.elements.acceptance);
    },
    async run(work, args, project) {
      const {patch} = args;
      if (patch.acceptance) {
        const full = await originals(work, project, args, projected ?? []);
        const acceptance = preserve(patch.acceptance, full);
        args = {...args, patch: {...patch, acceptance}};
      }
      return spec.run ? spec.run(work, args, project) : work.send(spec.method, project, args);
    },
  };
}
