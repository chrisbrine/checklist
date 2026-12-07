import ChecklistOwner
import ChecklistTransport
import Foundation

package struct WatchDetail: Sendable {
    package var rawHistory: Data?
    package var primary = WatchValue.null
    package var sections: [String: WatchValue] = [:]
    package var issues: [String: WatchIssue] = [:]
    package var members: WatchTicketPage?
    package var next: String?
    package var reset = false

    package static func read(_ client: ChecklistClient, entry: WatchNavigation.Entry, cursor: String?,
                     generation: String?) async throws -> Self {
        do { return try await fetch(client, entry: entry, cursor: cursor, generation: generation) }
        catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            var fresh = try await fetch(client, entry: entry, cursor: nil, generation: generation)
            fresh.reset = true
            return fresh
        }
    }

    private static func fetch(_ client: ChecklistClient, entry: WatchNavigation.Entry, cursor: String?,
                              generation: String?) async throws -> Self {
        let request = DetailRead(client: client, id: entry.destination.id, cursor: cursor, generation: generation)
        var detail = Self()
        switch entry.destination {
        case .ticket:
            return try await ticketDetail(request, panel: entry.panel)
        case .triage:
            return try await triageDetail(request, panel: entry.panel)
        case .batch:
            let result = try await request.scoped(request.base + ["batches", request.id.id])
            detail.primary = try request.exact(result["batch"].fields.isEmpty ? result : result["batch"])
            if result["batch"].fields.isEmpty == false { detail.sections["Batch details"] = result }
        case .epic:
            return try await epicDetail(request, archived: entry.archived)
        case .project:
            detail.primary = try await request.scoped(request.base + ["settings"])
            guard detail.primary["id"].string.opaqueID == request.id.id.opaqueID else { throw ClientError.invalidResponse }
            await detail.add("Effective rules") { try await request.scoped(request.base + ["policy"]) }
            await detail.add("Taxonomy") { try await request.scoped(request.base + ["taxonomy"]) }
        case .evidence(let target):
            detail.primary = target.metadata
            if !target.isRetained {
                await detail.add("Evidence") {
                    try await EvidenceReader(client: client).metadata(target, representation: .preview)
                }
            }
        }
        return detail
    }

    private static func ticketDetail(_ request: DetailRead, panel: TicketPanel) async throws -> Self {
        var detail = Self()
        let response = try await request.scoped(request.ticket)
        detail.primary = try request.exact(response["task"].fields.isEmpty ? response : response["task"])
        switch panel {
        case .summary:
            await detail.add("Relations") { try await request.scoped(request.ticket + ["relations"]) }
        case .history:
            try await detail.addHistory(request, key: "task_id")
        case .attachments:
            try await detail.addPage("Attachments", cursorKey: "next_cursor") {
                try await request.scoped(request.ticket + ["attachments"], request.page)
            }
        case .evidence:
            let history = request.cursor.map { [URLQueryItem(name: "history_cursor", value: $0)] } ?? []
            try await detail.addPage("Work & evidence", cursorKey: "next_history_cursor", moreKey: "has_more_records") {
                try await request.scoped(request.ticket + ["context"], history + [.init(name: "detail_level", value: "full")])
            }
            await detail.add("Work health") { try await request.scoped(request.ticket + ["health"]) }
        }
        return detail
    }
    private static func triageDetail(_ request: DetailRead, panel: TicketPanel) async throws -> Self {
        var detail = Self()
        let result = try await request.scoped(request.base + ["triages"], [.init(name: "triage_id", value: request.id.id),
                                                           .init(name: "include_archived", value: "true")])
        detail.primary = try request.exact(result["groups"].array.first ?? .null)
        if panel == .history {
            try await detail.addHistory(request, key: "triage_id")
        } else {
            try await detail.addPage("Batches", cursorKey: "next_cursor") {
                try await request.scoped(request.base + ["batches"], [.init(name: "triage_id", value: request.id.id)] + request.page)
            }
        }
        return detail
    }
    private static func epicDetail(_ request: DetailRead, archived: Bool) async throws -> Self {
        var detail = Self()
        let id = request.id
        let result = try await request.scoped(request.base + ["epics"], [.init(name: "epic_id", value: id.id)])
        guard case .array = result["groups"] else { throw ClientError.invalidResponse }
        detail.primary = try request.exact(result["groups"].array.first ?? .null)
        var query = WatchQuery(project: id.project, epic: id.id)
        query.archived = archived
        let response = try await request.client.readWatchProjection(query.request(cursor: request.cursor, generation: request.generation))
        let members = try WatchTicketPage(response.decode(WatchValue.self), project: id.project, excluding: [])
        detail.members = members
        detail.next = members.next
        return detail
    }
    private mutating func addHistory(_ request: DetailRead, key: String) async throws {
        var source: Data?
        try await addPage("History", cursorKey: "next_cursor") {
            let projection = try await request.history(key)
            let history = try projection.decode(WatchValue.self)
            if history["messages"].array.contains(where: hasRichNote) { source = projection.body }
            return history
        }
        rawHistory = source
    }

    private mutating func addPage(_ label: String, cursorKey: String, moreKey: String = "has_more",
                                  _ read: () async throws -> WatchValue) async throws {
        do {
            let value = try await read()
            sections[label] = value
            if value[moreKey].bool != false { next = value[cursorKey].string }
        } catch let error as ClientError {
            if case .refused(_, "CURSOR_RESET") = error { throw error }
            issues[label] = WatchIssue(error)
        } catch { issues[label] = WatchIssue(error) }
    }

    private mutating func add(_ label: String, _ read: () async throws -> WatchValue) async {
        do { sections[label] = try await read() }
        catch { issues[label] = WatchIssue(error) }
    }
}

private struct DetailRead {
    let client: ChecklistClient
    let id: WatchID
    let cursor: String?
    let generation: String?

    var base: [String] { ["v1", "projects", id.project] }
    var ticket: [String] { base + ["tickets", id.id] }
    var page: [URLQueryItem] { cursor.map { [URLQueryItem(name: "cursor", value: $0)] } ?? [] }

    func scoped(_ path: [String], _ args: [URLQueryItem] = []) async throws -> WatchValue {
        try await client.watchRead(path, project: id.project, generation: generation, args)
    }
    func exact(_ record: WatchValue) throws -> WatchValue {
        guard WatchRow(record, project: id.project)?.id == id else { throw WatchIssue.missing }
        return record
    }
    func history(_ key: String) async throws -> Projection {
        try await client.readWatchProjection(.init(base + ["history"], arguments: page + [
            .init(name: key, value: id.id), .init(name: "limit", value: "40"),
        ], projectID: id.project, scopeGeneration: generation))
    }
}

private func hasRichNote(_ value: WatchValue) -> Bool {
    value["content"] != .null || value["note_revisions"].array.contains { $0["content"] != .null }
}
