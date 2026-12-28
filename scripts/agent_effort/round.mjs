// Matched disposable exercise. Counters and times are synthetic, never billing data.
import {followUp} from '../../skills/checklist/scripts/coordination.mjs'
import {planBurst} from '../../skills/checklist/scripts/coordinator.mjs'
import {taskRead} from '../../skills/checklist/scripts/reads.mjs'

const scope = {session: 'demo', access: 1, project_id: 'board', kind: 'work', tag_ids: []}
const worker = {eligible: true, sameScope: true, hasContext: true, state: 'idle', canResume: true}
const job = {authorized: true, routeAvailable: true}

export function replay(mode) {
  const rows = []
  const reduced = mode !== 'before'
  const emit = (kind, role = 'worker', counters = {}) => {
    const number = rows.length
    rows.push({kind, role, id: String(number), at: number * 100, ticket: 'one',
      project: 'board', model: 'fixture', ...counters})
  }
  const read = (warm = false) => {
    emit('checklist')
    const previous = {scope, verbatim: true, versions: {pins: 'fixture'}}
    const args = reduced ? taskRead(scope, 'one', warm && previous) : {detail_level: 'full'}
    if (args.detail_level === 'full') emit('fullRead')
    emit('usage', 'worker', {uncached: args.context_versions ? 50 : 100, cached: 0, output: 10})
  }
  emit('start', 'coordinator')
  emit('start')
  read()
  emit('failedCheck')
  emit('rework')
  const reuse = reduced && followUp(job, worker) === 'resume'
  if (!reuse) {
    emit('start')
    read()
  }
  read(reuse)
  const updates = ['test', 'build', 'ready'].map(eventId => ({
    eventId, project: 'board', ticket: 'one', recipient: 'lead', conversation: 'work',
    kind: 'progress', hostCovered: eventId === 'ready',
  }))
  emit('hostNotice', 'coordinator')
  for (const group of reduced ? planBurst({scope, updates}).notices : updates.map(item => [item])) {
    emit('notice', 'coordinator')
    emit('checklist', 'coordinator')
    emit('usage', 'coordinator', {uncached: 20 + group.length, cached: 100, output: 5})
  }
  if (mode === 'noisy') {
    emit('checklist', 'coordinator')
    emit('usage', 'coordinator', {uncached: 40, cached: 100, output: 5})
  }
  if (followUp({...job, review: true}, worker) !== 'independent-review') throw Error('Review skipped')
  emit('start', 'reviewer')
  emit('checklist', 'reviewer')
  emit('usage', 'reviewer', {uncached: 100, cached: 0, output: 20})
  emit('done', 'reviewer')
  return rows
}
