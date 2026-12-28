// Callers retain the original blocks verbatim in their current conversation.
// Scope includes current session, access generation, project, kind and tags.
function scopeKey(scope) {
  if (!scope) return null
  const {session, access, project_id, kind, tag_ids} = scope
  if (![session, project_id, kind].every(nonblank) || !Array.isArray(tag_ids) || !tag_ids.every(nonblank)) return null
  if (!(nonblank(access) || (Number.isSafeInteger(access) && access > 0))) return null
  return JSON.stringify([session, access, project_id, kind, [...tag_ids].sort()])
}

export function taskRead(scope, task_id, previous, need) {
  const args = {project_id: scope.project_id, task_id}
  if (['body', 'history', 'evidence'].includes(need)) args.detail_level = 'full'
  const key = scopeKey(scope)
  if (key && previous?.verbatim === true && !previous.truncated && key === scopeKey(previous.scope)) {
    args.context_versions = previous.versions
  }
  return args
}

// Only retain complete project blocks in the current in-memory result set.
// A later response may omit an unchanged block. Never reconstruct it from a cursor.
export function retainedContext(scope, reply, sentVersions) {
  const {task, project} = reply
  if (!project?.context_versions || !task || reply.incomplete || project.truncated) return
  if (reply.truncated !== false && project.blocks_complete !== true) return
  const actual = {...scope, project_id: project.id, kind: task.kind, tag_ids: task.tag_ids}
  if (!scopeKey(scope) || scopeKey(scope) !== scopeKey(actual)) return
  const blocks = ['brief', 'pinned_decisions', 'policy']
  const present = key => project[key] != null ||
    (sentVersions?.[key === 'pinned_decisions' ? 'pins' : key] && project.unchanged?.includes(key))
  if (!blocks.every(present)) return
  return {scope: actual, versions: project.context_versions, verbatim: true}
}

// Keep one representation. Never discard the action, pending requests or findings.
export function resultBody(reply) {
  const body = reply.structuredContent ?? JSON.parse(reply.content[0].text)
  if (reply.isError || body.error) {
    const code = body.error?.code ?? body.code ?? 'READ_FAILED'
    throw Object.assign(new Error(code), {code, body})
  }
  return presentResult(body)
}

// Only remove the exact compatibility rendering of a complete structured note.
// Keep user-provided content, owner decisions and evidence opaque.
function presentResult(body) {
  if (!body || typeof body !== 'object') return body
  if (Array.isArray(body)) {
    const values = body.map(presentResult)
    return values.some((v, i) => v !== body[i]) ? values : body
  }
  let result = body
  for (const key of ['data', 'items', 'item', 'message', 'messages', 'recent_messages', 'entries', 'revisions']) {
    if (!Object.hasOwn(body, key)) continue
    const value = presentResult(body[key])
    if (value !== body[key]) result = {...result, [key]: value}
  }
  return compactNote(result)
}

function compactNote(body) {
  if (!body.id || typeof body.body !== 'string' || !body.body || body.body_truncated ||
      body.truncated || body.content != null || body.grants_authority !== false) return body
  const header = [body.purpose_label && '[' + body.purpose_label + ']',
    body.action_requested && 'Action requested: ' + body.action_requested].filter(Boolean).join(' ')
  if (body.text_fallback === (header ? header + '\n\n' : '') + body.body) {
    const result = {...body}
    delete result.text_fallback
    return result
  }
  return body
}

function mergePage(members, page, incremental) {
  const delta = page.changed_since_cursor
  if (incremental && (!delta?.cursor_valid || page.page.exit_tracking_truncated)) {
    throw Object.assign(new Error('Incomplete delta'), {code: 'CURSOR_RESET'})
  }
  for (const id of delta?.exited_task_ids ?? []) members.delete(id)
  for (const row of page.members) members.set(row.task_id, row)
}

function validatePage(page, received) {
  if (page.page.members_truncated || page.triage?.members_truncated) {
    throw Object.assign(new Error('Use scoped task_list for complete membership'), {
      code: 'MEMBERS_TRUNCATED',
    })
  }
  for (const row of page.members) {
    if (received.has(row.task_id)) throw Object.assign(new Error('Overlapping pages'), {code: 'CURSOR_RESET'})
    received.add(row.task_id)
  }
}

function checkSnapshot(first, page) {
  if (first && (first.triage?.revision !== page.triage?.revision ||
        first.page.total_members !== page.page.total_members ||
        JSON.stringify(first.summary) !== JSON.stringify(page.summary))) {
    throw Object.assign(new Error('Triage changed between pages'), {code: 'CURSOR_RESET'})
  }
}

async function collect(read, args, prior) {
  const members = new Map(prior?.members)
  const seen = new Set()
  const received = new Set()
  let cursor
  let first
  let cursorTruncated = false
  do {
    const page = await read(cursor ? {...args, cursor} : args)
    validatePage(page, received)
    cursorTruncated ||= page.page.cursor_members_truncated
    checkSnapshot(first, page)
    first ??= page
    mergePage(members, page, Boolean(prior))
    if (!page.page.has_more) break
    cursor = page.page.next_cursor
    if (!cursor || seen.has(cursor)) throw new Error('Incomplete overview')
    seen.add(cursor)
  } while (cursor)
  if (members.size !== first.page.total_members || received.size !== first.page.total_matching) {
    throw Object.assign(new Error('Membership changed'), {code: 'CURSOR_RESET'})
  }
  return {
    members, summary: first.summary, changes: first.changed_since_cursor,
    cursor: cursorTruncated ? null : first.snapshot_cursor,
  }
}

// Process an already available burst in one read cycle. Commit only complete snapshots.
// read returns the triage_overview body or throws a coded error. No background polling.
export async function overview(read, scope, triage_id, prior) {
  const args = {project_id: scope.project_id, triage_id, limit: 100}
  const key = scopeKey(scope)
  const saved = key && JSON.stringify([key, triage_id])
  try {
    if (saved && prior?.key === saved && prior.cursor && prior.members instanceof Map) {
      const delta = {...args, since_cursor: prior.cursor, changed_only: true}
      return {key: saved, ...await collect(read, delta, prior)}
    }
    return {key: saved, ...await collect(read, args, null)}
  } catch (error) {
    if (!['CURSOR_RESET', 'ANCHOR_UNAVAILABLE'].includes(error.code)) throw error
  }
  return {key: saved, ...await collect(read, args, null)}
}

// A status lookup is never claim authority. read returns a task_list body or throws.
// Keep one exact, project-scoped selector across pages and refuse ambiguous rows.
export async function ticketStatuses(read, project_id, keys, archived = false) {
  const ordered = statusKeys(project_id, keys, archived)
  const unique = new Set(ordered)
  if (!unique.size) return []
  if (unique.size > 200) throw new RangeError('Select at most 200 distinct keys per lookup')
  const args = statusArgs(project_id, [...unique], archived)
  const rows = new Map()
  const seen = new Set()
  const ids = new Set()
  let cursor
  do {
    const page = await read(cursor ? {...args, cursor} : args)
    validateStatuses(page, unique, rows, ids)
    if (!page.has_more) break
    cursor = page.next_cursor
    if (!nonblank(cursor) || seen.has(cursor) || !page.tasks.length) throw new Error('Incomplete ticket page')
    seen.add(cursor)
  } while (cursor)
  if (rows.size !== unique.size) throw new Error('Incomplete status lookup. Verify scope and archive state')
  return ordered.map(key => rows.get(key))
}

export function statusArgs(project_id, keys, archived) {
  return {project_id, archived, keys, fields: ['status_name'], limit: keys.length}
}

function nonblank(value) {
  return typeof value === 'string' && value.trim().length > 0
}

function validateStatuses(page, selected, rows, ids) {
  if (typeof page.has_more !== 'boolean' || page.total !== selected.size || !Array.isArray(page.tasks)) {
    throw new Error('Incomplete status lookup. Verify scope and archive state')
  }
  for (const row of page.tasks) {
    const key = row.key?.toUpperCase()
    if (!selected.has(key) || rows.has(key) || !nonblank(row.id) || ids.has(row.id) ||
        !Number.isSafeInteger(row.revision) || !nonblank(row.status_name)) {
      throw new Error('Unexpected or ambiguous ticket status')
    }
    rows.set(key, row)
    ids.add(row.id)
  }
}

export function statusKeys(project_id, keys, archived) {
  if (!nonblank(project_id) || !Array.isArray(keys) || typeof archived !== 'boolean') {
    throw new TypeError('Supply one project, ticket keys and a single archive state')
  }
  return keys.map(key => {
    if (!nonblank(key)) throw new TypeError('Missing ticket key')
    return key.trim().toUpperCase()
  })
}
