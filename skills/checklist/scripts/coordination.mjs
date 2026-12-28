// Pure decisions for an already enrolled caller. These never start a turn or send a note.
export function followUp(job, worker) {
  if (job.activeAssignment) return 'keep-holder'
  if (!job.authorized || !job.routeAvailable) return 'resolve-authority'
  if (job.review) return 'independent-review'
  if (!worker?.eligible || !worker.sameScope || !worker.hasContext) return 'fresh-worker'
  if (worker.state === 'running') return 'steer'
  if (worker.state === 'idle' && worker.canResume) return 'resume'
  return worker.state === 'unavailable' ? 'fresh-worker' : 'verify-status'
}

// One recipient, project, waiting ticket and conversation per delivery.
// Feed pending events again after reconnect with the ledger of confirmed sends.
// An unknown write outcome must be reconciled before passing it here again.
function route(event) {
  const fields = [event.project, event.ticket, event.recipient, event.conversation]
  if (![...fields, event.eventId].every(value => typeof value === 'string' && value.trim())) {
    throw new Error('Verify event and destination first')
  }
  return JSON.stringify(fields)
}

function mandatory(event) {
  return event.kind !== 'progress' || event.urgent || event.waiter || event.required ||
    event.expects_reply || event.action_requested
}

export function planUpdates(events, delivered = new Set()) {
  const immediate = []
  const routine = new Map()
  // A later blocker must not be masked by an earlier optional copy.
  const seen = new Set(delivered)
  const ordered = [...events.filter(mandatory), ...events.filter(event => !mandatory(event))]
  for (const event of ordered) {
    const destination = route(event)
    const key = JSON.stringify([destination, event.eventId])
    if (seen.has(key)) continue
    seen.add(key)
    const item = {key, event}
    // Only optional progress may be covered by a host report.
    if (mandatory(event)) {
      immediate.push([item])
    } else if (event.hostCovered !== true) {
      if (!routine.has(destination)) routine.set(destination, [])
      routine.get(destination).push(item)
    }
  }
  return [...immediate, ...routine.values()]
}

// In Code Mode pass only the requested declarations, selected by exact name.
// Collapse *only* an identical, complete Checklist server paragraph.
export function declarations(available, names) {
  const byName = new Map(available.map(tool => [tool.name, tool.description]))
  const shared = new Set()
  return [...new Set(names)].map(name => {
    const description = byName.get('mcp__checklist__' + name)
    if (!description) throw new Error('Refresh available tools before proceeding')
    return description.split('\n\n').filter(part => {
      if (!part.startsWith('Checklist coordinates project-scoped tickets,')) return true
      if (shared.has(part)) return false
      shared.add(part)
      return true
    }).join('\n\n')
  })
}
