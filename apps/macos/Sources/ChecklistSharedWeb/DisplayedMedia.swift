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
        let files: [WatchValue]
        let texts: [WatchValue]
        let example: MediaExampleAddress?

        init(_ row: WatchValue, example: MediaExampleAddress? = nil) throws {
            id = try row.requiredText(example == nil ? "id" : "item_id").opaqueID
            round = try row.requiredText("round_id").opaqueID
            target = row["target_id"].string.opaqueID
            revision = row["revision"].string
            files = row["originals"].array
            texts = row["texts"].array
            self.example = example
        }
    }

    /// The page reuses later rows when page one leads to the same continuation.
    /// DesktopProjection binds that handle to this view, round and list query.
    private struct Pages: Sendable {
        var first: [OpaqueID: Item] = [:]
        var later: [OpaqueID: Item] = [:]
        var continuation: String?

        subscript(_ id: OpaqueID) -> Item? { first[id] ?? later[id] }

        mutating func record(_ rows: [Item], more: Bool, next: String?) {
            if more {
                for row in rows { later[row.id] = row }
            } else {
                if next == nil || next != continuation { later.removeAll() }
                continuation = next
                first.removeAll()
                for row in rows { first[row.id] = row }
            }
        }
    }

    private(set) var header: WatchValue = .null
    private var items = Pages()
    private var examples: [OpaqueID: [Item]] = [:]
    private var group = Pages()

    func item(_ id: OpaqueID) -> Item? { items[id] ?? group[id] }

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
        case .header:
            guard summary["id"].string.opaqueID == path[2].opaqueID,
                  summary["project_id"].string.opaqueID == project else { throw WatchIssue.denied }
            install(summary)
        case .counts, .item: try recordDetail(detail, path: path, project: project)
        case .items, .examples:
            try validatePage(data, project: project, round: path[2])
            if kind == .examples { try approved(data, path: path, more: more) }
            else { try list(data, round: path[2].opaqueID, arguments: query.arguments, more: more) }
        }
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
            if items.later[row.id] != nil { items.later[row.id] = row }
            else { items.first[row.id] = row }
        }
    }

    private mutating func install(_ summary: WatchValue) {
        if header["id"] != summary["id"] { self = Self() }
        header = summary
    }

    private func validatePage(_ data: WatchValue, project: OpaqueID?, round: String) throws {
        guard data["project_id"].string.opaqueID == project, data["parent_id"].string.opaqueID == round.opaqueID
        else { throw WatchIssue.denied }
    }

    private mutating func list(_ data: WatchValue, round: OpaqueID, arguments: [URLQueryItem], more: Bool) throws {
        let rows = try data.requireArray("rows").map { try Item($0) }
        guard rows.allSatisfy({ $0.round == round }) else { throw WatchIssue.denied }
        // Directions have their own list. Open examples are kept independently
        // until a new round is installed or that example list is read again.
        let next = data["next_cursor"].string
        if arguments.contains(where: MediaRead.isGroup) {
            group.record(rows, more: more, next: next)
        } else {
            if !more { group = Pages() }
            items.record(rows, more: more, next: next)
        }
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
