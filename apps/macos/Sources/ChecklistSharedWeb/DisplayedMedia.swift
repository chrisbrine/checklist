import ChecklistEvidence
import ChecklistTransport
import Foundation

/// Keep just the file identities for this round. A historical example belongs
/// to its source item, but its lease is granted by the displayed round.
struct DisplayedMedia: Sendable {
    struct Item: Sendable {
        let id: OpaqueID
        let round: OpaqueID
        let target: OpaqueID?
        let revision: String?
        let task: OpaqueID?
        let files: [WatchValue]
        let texts: [WatchValue]
        let example: MediaExampleAddress?

        init(_ row: WatchValue, example: MediaExampleAddress? = nil) throws {
            id = try row.requiredText(example == nil ? "id" : "item_id").opaqueID
            round = try row.requiredText("round_id").opaqueID
            target = row["target_id"].string.opaqueID
            task = row["task"]["id"].string.opaqueID
            revision = row["revision"].string
            files = row["originals"].array
            texts = row["texts"].array
            self.example = example
        }
    }

    /// The page reuses later rows when page one leads to the same continuation.
    /// DesktopProjection binds that handle to this view, round and list query.
    private struct Pages: Sendable {
        let scope: Data
        var first = Set<OpaqueID>()
        var later = Set<OpaqueID>()
        var continuation: String?

        func contains(_ id: OpaqueID) -> Bool { first.contains(id) || later.contains(id) }

        mutating func record(_ rows: [Item], more: Bool, next: String?) -> Set<OpaqueID> {
            if more {
                later.formUnion(rows.map(\.id))
                return []
            }
            var replaced = first
            if next == nil || next != continuation {
                replaced.formUnion(later)
                later.removeAll()
            }
            continuation = next
            first = Set(rows.map(\.id))
            return replaced.subtracting(first)
        }
    }

    private(set) var waitingRounds: [WatchValue] = []
    private(set) var result: WatchValue = .null
    private(set) var header: WatchValue = .null
    // Cards, the character picker and Directions can read different lists
    // concurrently. Share one current file identity for any overlapping rows.
    private static let listLimit = 8
    private var lists: [Pages] = []
    private var items: [OpaqueID: Item] = [:]
    private var detail: Item?
    private var followUp: OpaqueID?
    private var recipients = Set<OpaqueID>()

    func listsTicket(_ id: OpaqueID) -> Bool {
        header["task"]["id"].string.opaqueID == id || recipients.contains(id) ||
            followUp == id || detail?.task == id || items.values.contains { $0.task == id }
    }

    private var examples: [OpaqueID: [Item]] = [:]

    func item(_ id: OpaqueID) -> Item? { items[id] ?? (detail?.id == id ? detail : nil) }

    func find(round: OpaqueID, id: OpaqueID, target: OpaqueID) -> Item? {
        if let row = item(id), row.round == round, row.target == target { return row }
        return examples.values.lazy.joined().first { $0.id == id && $0.round == round && $0.target == target }
    }

    mutating func record(_ data: WatchValue, for query: ProjectionQuery, kind: MediaRead) throws {
        let path = Array(query.path.dropFirst(6))
        let project = query.projectID.opaqueID
        let detail = data["item"], summary = detail["summary"]
        let more = query.arguments.contains { $0.name == "cursor" }
        switch kind {
        case .types, .rounds:
            guard data["project_id"].string.opaqueID == project else { throw WatchIssue.denied }
            if kind == .rounds { recordRounds(data, query: query, more: more) }
        case .header:
            guard summary["id"].string.opaqueID == path[2].opaqueID,
                  summary["project_id"].string.opaqueID == project else { throw WatchIssue.denied }
            install(summary)
            recordRecipients(detail, query: query)
        case .counts, .item:
            guard current(path[2]) else { return }
            try recordDetail(detail, path: path, project: project)
        case .items, .examples:
            guard current(path[2]) else { return }
            try validatePage(data, project: project, round: path[2])
            if kind == .examples { try approved(data, path: path, more: more) }
            else { try list(data, round: path[2].opaqueID, query: query, more: more) }
        }
    }

    private mutating func recordRecipients(_ detail: WatchValue, query: ProjectionQuery) {
        result = detail["result"]
        if !query.arguments.contains(where: { $0.name == "tickets" }) { recipients.removeAll() }
        recipients.formUnion(result["tickets"].array.compactMap { $0["id"].string.opaqueID })
    }

    private mutating func recordRounds(_ data: WatchValue, query: ProjectionQuery, more: Bool) {
        guard let project = query.projectID.opaqueID,
              query.arguments.contains(URLQueryItem(name: "state", value: "live")) else { return }
        if !more { waitingRounds = [] }
        guard waitingRounds.count < 2 else { return }
        let waiting = data["rows"].array.filter { row in
            row["project_id"].string.opaqueID == project && row["type_retired"].bool == false &&
                (Int(row["waiting_count"].string ?? "") ?? 0) > 0 && ["draft", "open"].contains(row["state"].string)
        }
        waitingRounds += waiting.prefix(2 - waitingRounds.count)
    }

    /// A read started before a round switch cannot restore the previous round's leases.
    private func current(_ round: String) -> Bool {
        guard let active = header["id"].string else { return true }
        return active.opaqueID == round.opaqueID
    }

    private mutating func recordDetail(_ detail: WatchValue, path: [String], project: OpaqueID?) throws {
        let summary = detail["summary"]
        if path.count == 4 {
            guard detail["round_id"].string.opaqueID == path[2].opaqueID,
                  detail["project_id"].string.opaqueID == project else { throw WatchIssue.denied }
        } else {
            let row = try Item(summary)
            guard row.id == path[4].opaqueID, row.round == path[2].opaqueID,
                  summary["project_id"].string.opaqueID == project else { throw WatchIssue.denied }
            followUp = detail["follow_up"]["task"]["id"].string.opaqueID
            if items[row.id] != nil { items[row.id] = row }
            else { self.detail = row }
        }
    }

    private mutating func install(_ summary: WatchValue) {
        if header["id"].string.opaqueID != summary["id"].string.opaqueID {
            let rounds = waitingRounds
            self = Self()
            waitingRounds = rounds
        }
        header = summary
    }

    private func validatePage(_ data: WatchValue, project: OpaqueID?, round: String) throws {
        guard data["project_id"].string.opaqueID == project, data["parent_id"].string.opaqueID == round.opaqueID
        else { throw WatchIssue.denied }
    }

    private mutating func list(_ data: WatchValue, round: OpaqueID, query: ProjectionQuery, more: Bool) throws {
        let rows = try data.requireArray("rows").map { try Item($0) }
        guard rows.allSatisfy({ $0.round == round }) else { throw WatchIssue.denied }
        let scope = try DesktopProjection.scope(query.path, query.arguments, "cursor")
        let index = lists.firstIndex { $0.scope == scope }
        var pages = index.map { lists.remove(at: $0) } ?? Pages(scope: scope)
        var removed = pages.record(rows, more: more, next: data["next_cursor"].string)
        lists.insert(pages, at: 0)
        if lists.count > Self.listLimit {
            let oldest = lists.removeLast()
            removed.formUnion(oldest.first)
            removed.formUnion(oldest.later)
        }
        for id in removed where !lists.contains(where: { $0.contains(id) }) {
            items[id] = nil
        }
        for row in rows { items[row.id] = row }
        if !more { followUp = nil }
        if !more || detail.map({ items[$0.id] != nil }) == true { detail = nil }
    }

    private mutating func approved(_ data: WatchValue, path: [String], more: Bool) throws {
        let parent = path[4].opaqueID
        let rows = try data.requireArray("rows").map { row in
            let address = try MediaExampleAddress(project: row.requiredText("project_id"), round: path[2],
                target: row.requiredText("target_id"), decision: row.requiredText("id"))
            guard row["round_id"].string.opaqueID != path[2].opaqueID else { throw WatchIssue.denied }
            return try Item(row, example: address)
        }
        examples[parent] = (more ? examples[parent] ?? [] : []) + rows
    }
}
