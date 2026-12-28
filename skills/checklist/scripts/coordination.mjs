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
export function route(event) {
  const fields = [event.project, event.ticket, event.recipient, event.conversation]
  if (![...fields, event.eventId].every(value => typeof value === 'string' && value.trim())) {
    throw new Error('Verify event and destination first')
  }
  if (event.generation != null) {
    if (!Number.isSafeInteger(event.generation) || event.generation < 1) throw Error('Invalid recipient generation')
    fields.push(event.generation)
  }
  return JSON.stringify(fields)
}

function mandatory(event) {
  return event.kind !== 'progress' || event.urgent || event.waiter || event.required ||
    event.expects_reply || event.action_requested
}

// Resolve coverage before scheduling. A progress receipt never acknowledges a blocker.
// Keep the original two-part key for routine progress, including older ledgers.
function collectUpdates(events) {
  const immediate = new Map()
  const progress = new Map()
  const covered = new Set()
  for (const event of events) {
    const destination = route(event)
    const base = [destination, event.eventId]
    const key = JSON.stringify(base)
    if (mandatory(event)) {
      covered.add(key)
      const receipt = JSON.stringify([...base, event.kind])
      if (!immediate.has(receipt)) immediate.set(receipt, {key: receipt, event})
    } else if (event.hostCovered === true) {
      covered.add(key)
    } else if (!progress.has(key)) {
      progress.set(key, {destination, event})
    }
  }
  return {immediate, progress, covered}
}

// A confirmed mandatory notice also covers optional progress, never the reverse.
// Derive just the matching two-part key. Other mandatory kinds stay independent.
function confirmedKeys(delivered) {
  const confirmed = new Set()
  for (const key of delivered) {
    confirmed.add(key)
    let parts
    try {
      parts = JSON.parse(key)
    } catch {
      continue // Unrecognized ledger entries cannot cover another delivery.
    }
    if (Array.isArray(parts) && parts.length === 3 && parts.every(v => typeof v === 'string')) {
      confirmed.add(JSON.stringify(parts.slice(0, 2)))
    }
  }
  return confirmed
}

export function hostCoverage(events, prior = []) {
  const keys = new Set(prior)
  for (const event of events) {
    if (event.hostCovered === true && !mandatory(event)) keys.add(JSON.stringify([route(event), event.eventId]))
  }
  // Host confirmations may cover only two-part optional receipts.
  return [...keys].filter(key => {
    let parts
    try { parts = JSON.parse(key) } catch { return false }
    return Array.isArray(parts) && parts.length === 2 && parts.every(value => typeof value === 'string')
  })
}

export function planUpdates(events, delivered = []) {
  const confirmed = confirmedKeys(delivered)
  const {immediate, progress, covered} = collectUpdates(events)
  const notices = []
  for (const item of immediate.values()) {
    if (!confirmed.has(item.key)) notices.push([item])
  }
  const routine = new Map()
  for (const [key, {destination, event}] of progress) {
    if (covered.has(key) || confirmed.has(key)) continue
    if (!routine.has(destination)) routine.set(destination, [])
    routine.get(destination).push({key, event})
  }
  return [...notices, ...routine.values()]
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
