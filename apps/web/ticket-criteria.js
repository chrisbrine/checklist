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

function preserve(items, original) {
  const byText = new Map();
  for (const row of original) {
    const text = (row.text ?? row).trim();
    if (/[\r\n]/.test(text)) throw new Error("This list contains a multiline criterion. Keep the original criteria intact.");
    if (!byText.has(text)) byText.set(text, []);
    byText.get(text).push(row);
  }
  // Equal lines keep their original identity in order. If only some survive
  // there is no safe way to infer which proof requirements the owner removed.
  for (const [text, rows] of byText) {
    if (rows.length < 2) continue;
    const remaining = items.filter(item => item === text).length;
    if (remaining && remaining < rows.length) throw new Error("Cannot identify which duplicate criterion to keep. Restore the duplicate lines.");
  }
  return items.map(text => byText.get(text)?.shift() ?? text);
}

export function withCriteria(spec, projected) {
  return {...spec, async run(work, args, project) {
    const {patch} = args;
    if (patch.acceptance) {
      const full = await originals(work, project, args, projected ?? []);
      const acceptance = preserve(patch.acceptance, full);
      args = {...args, patch: {...patch, acceptance}};
    }
    return spec.run ? spec.run(work, args, project) : work.send(spec.method, project, args);
  }};
}
