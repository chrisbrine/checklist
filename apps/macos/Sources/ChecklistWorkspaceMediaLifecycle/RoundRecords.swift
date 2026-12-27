import ChecklistMedia
import ChecklistTransport
import Foundation

struct RoundRecords: Equatable, Sendable {
    let header: WatchValue
    let rows: [MediaRow]
    let epics: [MediaRow]
    let closure: MediaRoundClosure?
    var tickets: [MediaRow] = []
    var search: String?

    var state: String { header["state"].string ?? "" }
    var title: String { header.text("title") ?? "Media round" }
    var list: WatchValue { Self.list(header) }
    var active: Bool { ["draft", "open"].contains(state) }
    var attention: Bool { !header["attention"].array.isEmpty || !header["attention_ids"].array.isEmpty }

    static func fetch(_ api: MediaClient, round: String, search: String? = nil) async throws -> Self {
        let header = try await api.exact(.roundHeader(round))
        guard ["draft", "open", "closed", "canceled", "archived"].contains(header["state"].string ?? ""),
              try header.requiredRevision() > 0 else { throw WatchIssue.changed }
        let rows = try await items(api, round: round, list: list(header))
        let open = header["state"].string == "open"
        let epics = open && rows.contains(where: \.reworkable) ? try await catalog(api, search: nil) : []
        let closure = open ? try await MediaRoundClosure.read(round, using: api) : nil
        if let closure, try closure.fields != MediaRoundFence(header: header).manifest() { throw WatchIssue.changed }
        var records = Self(header: header, rows: rows, epics: epics, closure: closure)
        if let search { try await records.find(api, search: search) }
        return records
    }

    mutating func find(_ api: MediaClient, search: String) async throws {
        tickets = try await Self.catalog(api, search: search)
        self.search = search
    }

    private static func list(_ header: WatchValue) -> WatchValue {
        let fields = header["type_revision"]["schema"]["fields"].array.compactMap { $0["id"].string }
        return .object(["group_by": .array(fields.prefix(2).map(WatchValue.string))])
    }

    private static func items(_ api: MediaClient, round: String, list: WatchValue) async throws -> [MediaRow] {
        var rows: [MediaRow] = []
        var cursor: String?
        var seen = Set<OpaqueID>()
        repeat {
            try Task.checkCancellation()
            var args: [String: WatchValue] = ["round_id": .string(round), "limit": .integer(50), "list": list]
            args["cursor"] = cursor.map(WatchValue.string)
            let page = try await MediaPage(api.query("media_item_page", args), round: round)
            guard page.rows.allSatisfy({ seen.insert($0.id.opaqueID).inserted }) else { throw WatchIssue.changed }
            rows += page.rows
            cursor = page.next
        } while cursor != nil
        return rows
    }

    private static func catalog(_ api: MediaClient, search: String?) async throws -> [MediaRow] {
        var cursor: String?
        var seen = Set<OpaqueID>(), rows: [MediaRow] = []
        repeat {
            try Task.checkCancellation()
            let data = try await catalogPage(api, search: search, cursor: cursor)
            let page = try data.requireArray(search == nil ? "groups" : "tasks").map { try MediaRow($0) }
            cursor = data["next_cursor"].string
            guard !page.isEmpty || cursor == nil else { throw WatchIssue.changed }
            for row in page {
                guard seen.insert(row.id.opaqueID).inserted,
                      row.record["project_id"].string.opaqueID == api.project.opaqueID else { throw WatchIssue.changed }
                if row.record["archived"].bool != true && row.record["trashed"].bool != true { rows.append(row) }
            }
        } while cursor != nil
        return rows
    }

    private static func catalogPage(_ api: MediaClient, search: String?, cursor: String?) async throws -> WatchValue {
        if let search { return try await api.tickets(text: search, after: cursor) }
        var args = [URLQueryItem(name: "limit", value: "40")]
        if let cursor { args.append(URLQueryItem(name: "cursor", value: cursor)) }
        return try await api.client.ownerRead(["v1", "projects", api.project, "epics"], project: api.project, arguments: args)
    }

    var links: [String] {
        var seen = Set<OpaqueID>()
        return ([header] + rows.map(\.record)).compactMap { row in
            guard let id = row["task_id"].string ?? row["task"]["id"].string,
                  seen.insert(id.opaqueID).inserted else { return nil }
            return row["task"].text("key", "title") ?? id
        }
    }

    func verifyLinks(project: String) throws {
        guard !links.isEmpty else { throw WatchIssue.changed }
        for record in [header] + rows.map(\.record) {
            let task = record["task"]
            guard let id = record["task_id"].string ?? task["id"].string else { continue }
            guard id.opaqueID == task["id"].string.opaqueID, task["key"].string != nil, task["purged"].bool != true,
                  task["project_id"].string.map({ $0.opaqueID == project.opaqueID }) != false else { throw WatchIssue.changed }
        }
    }
}

extension MediaRow {
    var disposition: String { record["disposition"].string ?? "pending" }
    var reworkable: Bool { disposition == "changes_requested" && record["decision_id"].string != nil }
    var canCarry: Bool { !["stale", "pending"].contains(disposition) && record["decision_id"].string != nil }
    var group: [String: WatchValue] {
        record["group_path"].array.reduce(into: [:]) { result, field in
            if let id = field["field_id"].string, field["value"] != .null { result[id] = field["value"] }
        }
    }
    var groupName: String {
        record["group_path"].array.compactMap { $0["value"].display }.joined(separator: " › ")
    }
    var label: String { record.text("title", "name") ?? id }
}
