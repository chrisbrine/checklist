// On-demand, metadata-only accounting. Never open a host store or print raw records.
import {responseEvent} from './counters.mjs'
import {readFileSync} from 'node:fs'
import {pathToFileURL} from 'node:url'

const counters = ['uncached', 'cached', 'output']
const actions = ['wake', 'start', 'checklist', 'fullRead', 'notice', 'hostNotice', 'failedCheck', 'rework']
const kinds = new Set([...actions, 'usage', 'done'])
const roles = new Set(['worker', 'coordinator', 'reviewer', 'unknown'])

function count(n) {
  if (n == null) return null
  if (!Number.isSafeInteger(n) || n < 0) throw new Error('Invalid counter')
  return n
}

function normalize(row) {
  const {kind, id, project, model = 'unknown', role = 'unknown', at, ticket} = row
  if (!kinds.has(kind) || !roles.has(role) || !validId(id) || !validId(project)) {
    throw new Error('Invalid event or group')
  }
  if (!validModel(model)) {
    throw new Error('Invalid model label')
  }
  if (kind === 'done' && !validId(ticket)) throw new Error('Missing ticket')
  const wake = wakeId(row)
  const usage = kind === 'usage' ? counters.map(name => count(row[name])) : []
  return {kind, id, project, model, role, wake, at: count(at), ticket: validId(ticket) ? ticket : null, usage}
}

function wakeId({kind, id, wake_id, role}) {
  const wake = kind === 'wake' ? id : wake_id ?? null
  if (wake !== null && (!validId(wake) || role !== 'coordinator')) throw Error('Invalid coordinator wake')
  if (kind === 'wake' && wake_id != null && wake_id !== id) throw Error('Conflicting wake IDs')
  return wake
}

function validModel(value) {
  return typeof value === 'string' && /^[A-Za-z0-9._-]{1,40}$/.test(value)
}

function validId(value) {
  return typeof value === 'string' && value.trim().length > 0
}

function unique(rows) {
  const records = new Map()
  for (const raw of rows) {
    const row = normalize(raw.kind === 'codex' ? responseEvent(raw) : raw)
    const key = JSON.stringify([row.project, row.kind, row.kind === 'done' ? row.ticket : row.id])
    const prior = records.get(key)
    if (!prior) records.set(key, row)
    else if (row.kind !== 'done' && JSON.stringify(prior) !== JSON.stringify(row)) {
      throw new Error('Contradictory copies of an event')
    }
  }
  return [...records.values()]
}

function missingUsage(rows, field) {
  const assigned = new Set()
  const observed = new Set()
  for (const row of rows) {
    if (!row[field]) continue
    assigned.add(row[field])
    if (row.kind === 'usage') observed.add(row[field])
  }
  return assigned.size - observed.size
}

function totals(rows) {
  const sums = Object.fromEntries([...actions, ...counters].map(key => [key, 0]))
  let first = Infinity
  let last = -Infinity
  let missingTime = false
  let responses = 0
  for (const row of rows) {
    if (row.at == null) missingTime = true
    else {
      first = Math.min(first, row.at)
      last = Math.max(last, row.at)
    }
    if (row.kind === 'usage') {
      responses++
      counters.forEach((name, i) => {
        sums[name] = row.usage[i] == null || sums[name] == null ? null : sums[name] + row.usage[i]
      })
    } else if (row.kind !== 'done') sums[row.kind]++
  }
  const missingUsageTickets = missingUsage(rows, 'ticket')
  const missingUsageWakes = missingUsage(rows, 'wake')
  if (!responses || missingUsageTickets || missingUsageWakes) for (const name of counters) sums[name] = null
  return {...sums, responses, missingUsageTickets, missingUsageWakes, elapsedMs: missingTime || !rows.length ? null : last - first}
}

function partition(rows, key) {
  const groups = new Map()
  for (const row of rows) {
    const label = key(row)
    if (!groups.has(label)) groups.set(label, [])
    groups.get(label).push(row)
  }
  return groups
}

function summarize(rows, completed) {
  const byTicket = partition(rows, row => row.ticket)
  const finished = [...byTicket.keys()].filter(ticket => completed.has(ticket))
  const included = finished.flatMap(ticket => byTicket.get(ticket))
  const values = totals(included)
  return {
    completed: finished.length, all: totals(rows),
    completedTotals: values,
    meanPerCompleted: Object.fromEntries([...counters, ...actions].map(name =>
      [name, !finished.length || values[name] == null ? null : values[name] / finished.length])),
    unassigned: totals(byTicket.get(null) ?? []),
    unfinished: totals(rows.filter(row => row.ticket && !completed.has(row.ticket))),
  }
}

function wakeSummary(rows) {
  const groups = partition(rows.filter(row => row.wake), row => row.wake)
  const wakes = []
  for (const group of groups.values()) {
    const start = group.find(row => row.kind === 'wake')
    if (!start || group.some(row => row.ticket !== start.ticket)) throw Error('Check wake scope')
    wakes.push({ordinal: wakes.length + 1, ...totals(group)})
  }
  const meanPerWake = Object.fromEntries(counters.map(name => {
    if (!wakes.length || wakes.some(wake => wake[name] == null)) return [name, null]
    return [name, wakes.reduce((sum, wake) => sum + wake[name], 0) / wakes.length]
  }))
  return {wakes, meanPerWake, unlinkedCoordinatorResponses: rows.filter(row =>
    row.role === 'coordinator' && row.kind === 'usage' && !row.wake).length}
}

function projectSummary(rows, index) {
  const done = rows.filter(row => row.kind === 'done')
    .sort((a, b) => a.ticket.localeCompare(b.ticket))
  const completed = new Set(done.map(row => row.ticket))
  const tickets = partition(rows, row => row.ticket)
  // A closure alone is still evidence of a completed ticket without counters.
  const work = rows.filter(row => row.kind !== 'done' || tickets.get(row.ticket).length === 1)
  const groups = partition(work, row => JSON.stringify([row.model, row.role]))
  return {
    project: index + 1, ...summarize(rows, completed), ...wakeSummary(rows),
    tickets: done.map((row, i) => ({ordinal: i + 1, ...totals(tickets.get(row.ticket))})),
    byModelRole: [...groups.values()].map(group => ({
      model: group[0].model, role: group[0].role, ...summarize(group, completed),
    })),
  }
}

export function report(rows, partial = true) {
  const events = unique(rows)
  const projects = partition(events, row => row.project)
  return {partial, projects: [...projects.values()].map(projectSummary)}
}

function completedKeys(rows) {
  return [...new Set(rows.filter(row => row.kind === 'done')
    .map(row => JSON.stringify([row.project, row.ticket])))].sort()
}

export function compare(before, after, partial = true) {
  const keys = completedKeys(before)
  if (!keys.length || JSON.stringify(keys) !== JSON.stringify(completedKeys(after))) {
    throw new Error('Match the same completed workload')
  }
  const projects = [...new Set([...before, ...after].map(r => r.project))].sort()
  const groups = rows => {
    const byProject = partition(unique(rows), row => row.project)
    return projects.map((key, index) => projectSummary(byProject.get(key) ?? [], index))
  }
  const left = groups(before)
  const right = groups(after)
  return {partial, comparison: left.map((base, i) => {
    const current = right[i]
    const delta = Object.fromEntries(Object.keys(base.all).map(name => {
      const a = base.all[name]
      const b = current.all[name]
      return [name, a == null || b == null ? null : b - a]
    }))
    return {before: base, after: current, delta}
  })}
}

function read(path) {
  return readFileSync(path === '-' ? 0 : path, 'utf8').split(/\r?\n/).filter(Boolean)
    .map(line => JSON.parse(line))
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    const args = process.argv.slice(2)
    const paths = args.filter(arg => arg !== '--complete')
    const partial = !args.includes('--complete')
    if (![1, 2].includes(paths.length)) throw new Error('Expected one or two samples')
    const before = read(paths[0])
    const output = paths.length === 1 ? report(before, partial) : compare(before, read(paths[1]), partial)
    console.log(JSON.stringify(output, null, 2))
  } catch {
    console.error('Check event fields, distinct IDs and matching completed cases. See agent-effort.md.')
    process.exitCode = 1
  }
}
