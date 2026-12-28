// One invocation per burst in a single verified scope. No timers or persistent cache.
import {planUpdates, declarations, hostCoverage, route} from './coordination.mjs'
import {taskRead, statusKeys, statusArgs, ticketStatuses, overview, retainedContext} from './reads.mjs'

function unique(values = []) {
  if (!Array.isArray(values) || values.some(v => typeof v !== 'string' || !v.trim())) {
    throw new TypeError('Supply an array of nonblank identifiers')
  }
  return new Set(values)
}

function ticketRequests(scope, input) {
  const {project_id} = scope
  const requests = []
  for (const archived of [false, true]) {
    const raw = archived ? input.archivedStatuses : input.statuses
    const keys = [...new Set(statusKeys(project_id, raw ?? [], archived))]
    for (let i = 0; i < keys.length; i += 200) {
      requests.push({tool: 'task_list', args: statusArgs(project_id, keys.slice(i, i + 200), archived)})
    }
  }
  const full = unique(input.details)
  for (const id of new Set([...unique(input.actions), ...full])) {
    const args = taskRead(scope, id, input.previous, full.has(id) ? 'body' : 'summary')
    requests.push({tool: 'task_context', args})
  }
  return requests
}

function triageRequests(project_id, input) {
  const requests = []
  const keys = [...unique(input.counts)].map(key => key.trim().toUpperCase())
  for (const key of new Set(keys)) {
    const args = {project_id, key, fields: ['member_count', 'member_counts_by_status']}
    requests.push({tool: 'triage_list', args})
  }
  for (const triage_id of unique(input.changes)) {
    requests.push({tool: 'triage_overview', args: {project_id, triage_id}})
  }
  return requests
}

// Metadata only. Indices point to the original event, including its evidence and revision.
function noticeGroups(input) {
  const {scope, updates = []} = input
  if (updates.some(event => event.project !== scope.project_id)) throw Error('Mixed projects')
  const invalid = []
  const indices = new Map()
  updates.forEach((event, index) => {
    try {
      route(event)
      indices.set(event, index)
    } catch {
      invalid.push(index)
    }
  })
  const valid = [...indices.keys()]
  const covered = hostCoverage(valid, unique(input.covered))
  const notices = planUpdates(valid, [...unique(input.delivered), ...covered]).map(group =>
    group.map(({event, key}) => ({index: indices.get(event), key})))
  return {notices, covered, invalid}
}

function readPlan(input) {
  const {scope} = input
  const received = unique(input.received)
  const completions = [...unique(input.completions)].filter(id => !received.has(id))
  const requests = [...triageRequests(scope.project_id, input), ...ticketRequests(scope, input)]
  return {completions, requests}
}

export function planBurst(input) {
  return {...noticeGroups(input), ...readPlan(input)}
}

function validateCounts(reply, key) {
  const row = reply.groups?.[0]
  if (reply.groups?.length !== 1 || row.key?.toUpperCase() !== key.toUpperCase() ||
      !Number.isSafeInteger(row.member_count) || row.member_count < 0 || !row.member_counts_by_status) {
    throw Error('Unknown triage counts. Verify scope and archive state')
  }
  return row
}

async function readOne(request, scope, host) {
  const {tool, args} = request
  const read = params => host.read(tool, params)
  if (tool === 'task_list') return ticketStatuses(read, args.project_id, args.keys, args.archived)
  if (tool === 'triage_overview') {
    return overview(read, scope, args.triage_id, host.snapshots?.get(args.triage_id))
  }
  const reply = await read(args)
  return tool === 'triage_list' ? validateCounts(reply, args.key) : reply
}

// Only the caller can authorize delivery. Process notices before any optional reads.
// A completion event is not permission to poll or to assume a ticket is done.
export async function coordinate(input, host) {
  const {notices, covered, invalid} = noticeGroups(input)
  const failed = invalid.map(index => ({index, error: Error('Verify event and destination first')}))
  const deferred = []
  const attempted = []
  const blocked = new Set()
  for (const group of notices) {
    const destination = JSON.parse(group[0].key)[0]
    if (blocked.has(destination)) {
      deferred.push(group)
      continue
    }
    attempted.push(group)
    try {
      await host.notice(group.map(({index, key}) => ({event: input.updates[index], key})))
    } catch (error) {
      if (error?.scope !== 'destination' || ['FORBIDDEN', 'UNAUTHORIZED'].includes(error.code)) throw error
      blocked.add(destination)
      failed.push({error, group})
    }
  }
  if (failed.length) {
    throw Object.assign(new AggregateError(failed.map(f => f.error), 'Reconcile failed notices'), {failed, deferred, attempted, covered})
  }
  const plan = readPlan(input)
  const completions = new Map()
  for (const id of plan.completions) completions.set(id, await host.completion(id))
  const names = plan.requests.map(request => request.tool)
  const schemas = declarations(host.available ?? [], names)
  if (schemas.length) await host.discover(schemas)
  const reads = await readBurst(plan.requests, input, host)
  return {completions, reads, covered}
}

async function readBurst(requests, {scope, previous}, host) {
  const reads = []
  let retained = previous
  for (const request of requests) {
    const context = request.tool === 'task_context'
    if (context) {
      const level = request.args.detail_level === 'full' ? 'body' : 'summary'
      request.args = taskRead(scope, request.args.task_id, retained, level)
    }
    const value = await readOne(request, scope, host)
    reads.push({request, value})
    if (context) retained = retainedContext(scope, value, request.args.context_versions)
  }
  return reads
}
