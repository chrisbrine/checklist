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
    package var ticketGeneration: String?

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
        detail.ticketGeneration = request.generation
        let response = try await request.scoped(request.ticket)
        detail.primary = try request.exact(response["task"].fields.isEmpty ? response : response["task"])
        switch panel {
        case .summary:
            await detail.add("Relations") { try await request.scoped(request.ticket + ["relations"]) }
            await detail.addExternalRefs(request)
        case .history:
            try await detail.addHistory(request, key: "task_id")
        case .attachments:
            try await detail.addPage("Attachments", cursorKey: "next_cursor") {
                try await request.optional(request.ticket + ["attachments"], request.page)
            }
        case .evidence:
            try await detail.addWorkContext(request)
            await detail.add("Work health", quietlyMissing: true) { try await request.scoped(request.ticket + ["health"]) }
        }
        return detail
    }

    private mutating func addExternalRefs(_ request: DetailRead) async {
        guard primary["external_refs"].array.isEmpty, let revision = try? primary.requiredRevision() else { return }
        let query = OwnerTicketContextQuery(ticket: request.id, revision: revision, generation: request.generation)
        if let context = try? await query.read(using: request.client), !context.value["external_refs"].array.isEmpty {
            sections["External items"] = context.value
        }
    }

    private mutating func addWorkContext(_ request: DetailRead) async throws {
        let label = "Work & evidence"
        do {
            let revision = try primary.requiredRevision()
            let query = OwnerTicketContextQuery(ticket: request.id, revision: revision, generation: request.generation)
            let page = try await query.read(using: request.client, cursor: request.cursor)
            sections[label] = page?.value
            next = page?.next
        } catch ClientError.refused(let status, "CURSOR_RESET") where request.cursor != nil {
            throw ClientError.refused(status: status, code: "CURSOR_RESET")
        } catch { issues[label] = WatchIssue(error) }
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
        let result: WatchValue
        do {
            result = try await request.scoped(request.base + ["epics"], [.init(name: "epic_id", value: id.id)])
        } catch let error as ClientError where error.isUnavailableProjection {
            detail.reset = true
            return detail
        }
        let groups = try result.requireArray("groups")
        guard groups.count <= 1 else { throw ClientError.invalidResponse }
        guard let epic = groups.first else {
            detail.reset = true
            return detail
        }
        detail.primary = try request.exact(epic)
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

    private mutating func addPage(_ label: String, cursorKey: String,
                                  _ read: () async throws -> WatchValue) async throws {
        do {
            let value = try await read()
            sections[label] = value
            if value["has_more"].bool != false { next = value[cursorKey].string }
        } catch let error as ClientError {
            if case .refused(_, "CURSOR_RESET") = error { throw error }
            issues[label] = WatchIssue(error)
        } catch { issues[label] = WatchIssue(error) }
    }

    private mutating func add(_ label: String, quietlyMissing: Bool = false, _ read: () async throws -> WatchValue) async {
        do { sections[label] = try await read() }
        catch let error as ClientError where quietlyMissing && error.isUnavailableProjection {}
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
    func optional(_ path: [String], _ args: [URLQueryItem]) async throws -> WatchValue {
        do { return try await scoped(path, args) }
        catch let error as ClientError where error.isUnavailableProjection { return .null }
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
