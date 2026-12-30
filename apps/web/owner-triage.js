import {action, reason, required} from "./owner-dialog.js";
import {paths} from "./routes.js";

const stale = "Triage membership or ticket directions changed. Reopen the Triage and check again.";
const method = "triage_transition";

function collect(page, project, record, members) {
  const group = page.triage;
  if (!group || group.archived || group.id !== record.id || group.project_id !== project ||
      Number(group.revision) !== Number(record.revision)) throw new Error(stale);
  if (Number(group.member_count) > 1000) throw new Error("A transition supports up to 1,000 tickets.");
  for (const row of page.rows) {
    if (row.project_id !== project || !row.id || members.has(row.id) || !Number.isSafeInteger(Number(row.revision))) {
      throw new Error(stale);
    }
    members.set(row.id, Number(row.revision));
  }
}

async function snapshot(work, project, record, visible) {
  const members = new Map(), seen = new Set();
  let cursor, count;
  do {
    if (seen.has(cursor)) throw new Error(stale);
    seen.add(cursor);
    const page = await work.page(paths.triage(project, record.id, cursor));
    collect(page, project, record, members);
    count ??= Number(page.triage.member_count);
    if (count !== Number(page.triage.member_count) || members.size > count) throw new Error(stale);
    cursor = page.next_cursor;
    if (page.has_more !== Boolean(cursor) || cursor && !page.rows.length) throw new Error(stale);
  } while (cursor);
  if (members.size !== count || visible.some(row => members.get(row.id) !== Number(row.revision))) throw new Error(stale);
  return Object.fromEntries(members);
}

async function directions(work, project_id, revisions) {
  const entries = [];
  for (const [task_id, revision] of Object.entries(revisions)) {
    const {task, direction_cursor, project_id: scope} = await work.readOwner("task_context", {project_id, task_id});
    if (scope !== project_id || task?.id !== task_id || task.revision !== revision || typeof direction_cursor !== "string" ||
        !direction_cursor.trim()) throw new Error(stale);
    entries.push([task_id, direction_cursor]);
  }
  return Object.fromEntries(entries);
}

async function statuses(work, project) {
  const {item} = await work.page(paths.taxonomy(project));
  if (item.project_id !== project) throw new Error(stale);
  return item.statuses.filter(s => s.id && s.category && !s.retired && !["active", "review"].includes(s.category));
}

export function transitionForm(record, visible) {
  return action("Transition Triage", method, [], undefined, {inspect: true, async next(work, _, project) {
    const choices = await statuses(work, project);
    const options = [["", "Choose a status"], ...choices.map(s => [s.id, s.name])];
    return action("Preview transition", method, [required("target_status_id", "New status", options), reason], undefined, {
      async next(reader, values) {
        const status = choices.find(entry => entry.id === values.target_status_id);
        if (!status) throw new Error(stale);
        const prepare = async writer => {
          const revisions = await snapshot(writer, project, record, visible);
          const args = {triage_id: record.id, expected_revision: Number(record.revision), expected_member_revisions: revisions, ...values};
          if (status.category === "done" && Object.keys(revisions).length) {
            args.expected_direction_cursors = await directions(writer, project, revisions);
          }
          return args;
        };
        const before = await prepare(reader);
        return action("Transition Triage", method, [], undefined, {
          hint: "Move all " + Object.keys(before.expected_member_revisions).length + " tickets to " + status.name + ".",
          async run(writer) {
            if (JSON.stringify(before) !== JSON.stringify(await prepare(writer))) throw new Error(stale);
            return writer.send(method, project, before);
          },
        });
      },
    });
  }});
}
