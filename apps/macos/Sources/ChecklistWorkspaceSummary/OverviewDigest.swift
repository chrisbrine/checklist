import ChecklistSharedWeb
import Foundation

/// One window's frozen cutoff. Only new visits read another window's progress.
@MainActor
struct OverviewVisit {
    let key: String
    let view: UUID
    let project: PageID?
    let handle = UUID().uuidString
    let entered: Date
    let since: String
    let first: Bool
    var advanced = false

    init(key: String, view: UUID, project: PageID?, now: Date, defaults: UserDefaults) {
        (self.key, self.view, self.project, entered) = (key, view, project, now)
        let saved = defaults.object(forKey: key) as? Date
        first = saved == nil
        let baseline = min(saved ?? now.addingTimeInterval(-86_400), now)
        // Pin the very first lower bound even on partial display. Otherwise tomorrow's
        // first visit would drop completions hidden below the third row today.
        if first { defaults.set(baseline, forKey: key) }
        since = baseline.formatted(Date.ISO8601FormatStyle(includingFractionalSeconds: true))
    }

    var reply: [String: String] {
        ["since": since, "first": String(first), "visit": handle]
    }

    func record(_ time: Date, in defaults: UserDefaults) {
        let saved = defaults.object(forKey: key) as? Date
        defaults.set(max(saved ?? .distantPast, time), forKey: key)
    }
}

struct DigestPageInput {
    let rows: [SummaryScopedKey]
    let total: UInt64
    let next: String?
}

/// The host has delivered these rows. The page must still acknowledge rendering them.
struct DigestDisplay {
    private var trail: [DigestPageInput] = []
    private(set) var initial = false
    private(set) var clearable = false

    mutating func loading(continuation: Bool) {
        initial = false
        clearable = false
        if !continuation { trail.removeAll() }
    }

    mutating func record(_ event: OverviewDeliveredBatch.DigestEvent?) {
        switch event {
        case .initial(let page, let working):
            initial = page.next == nil && page.rows.count <= 3 && page.total == UInt64(page.rows.count)
                && working.isDisjoint(with: page.rows)
            clearable = initial && page.total > 0
        case .focused(let page, let cursor):
            append(page, after: cursor)
            guard !trail.isEmpty, page.next == nil, !page.rows.isEmpty else { return }
            let shown = trail.flatMap(\.rows)
            clearable = page.total == UInt64(shown.count) && Set(shown).count == shown.count
        case nil: break
        }
    }

    private mutating func append(_ page: DigestPageInput, after cursor: String?) {
        guard let cursor else { trail = [page]; return }
        guard trail.first?.total == page.total else { trail = []; return }
        // A backward cursor may differ from the forward cursor. A revisit must
        // reproduce an entire earlier page before it can replace its suffix.
        if let same = trail.firstIndex(where: { $0.rows == page.rows }) {
            trail = Array(trail.prefix(same))
        } else if let previous = trail.firstIndex(where: { $0.next == cursor }) {
            trail = Array(trail.prefix(previous + 1))
        } else {
            trail = []
            return
        }
        trail.append(page)
    }
}
