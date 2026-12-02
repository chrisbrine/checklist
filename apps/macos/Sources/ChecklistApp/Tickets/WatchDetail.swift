import ChecklistTransport
import Foundation

struct WatchDetail: Sendable {
    var primary = WatchValue.null
    var sections: [String: WatchValue] = [:]
    var issues: [String: WatchIssue] = [:]
    var members: WatchTicketPage?
    var next: String?
    var reset = false

    static func read(_ client: ChecklistClient, entry: WatchNavigation.Entry, cursor: String?,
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
        let id = entry.destination.id
        let base = ["v1", "projects", id.project]
        let ticket = base + ["tickets", id.id]
        let page = cursor.map { [URLQueryItem(name: "cursor", value: $0)] } ?? []
        func scoped(_ path: [String], _ args: [URLQueryItem] = []) async throws -> WatchValue {
            try await client.watchRead(path, project: id.project, generation: generation, args)
        }
        func exact(_ record: WatchValue) throws -> WatchValue {
            guard WatchRow(record, project: id.project)?.id == id else { throw WatchIssue.missing }
            return record
        }
        func history(_ key: String) async throws -> WatchValue {
            try await scoped(base + ["history"], page + [.init(name: key, value: id.id),
                                                        .init(name: "limit", value: "40")])
        }
        var detail = Self()
        switch entry.destination {
        case .ticket:
            let response = try await scoped(ticket)
            detail.primary = try exact(response["task"].fields.isEmpty ? response : response["task"])
            switch entry.panel {
            case .summary:
                await detail.add("Relations") { try await scoped(ticket + ["relations"]) }
            case .history:
                try await detail.addPage("History", cursorKey: "next_cursor") { try await history("task_id") }
            case .attachments:
                try await detail.addPage("Attachments", cursorKey: "next_cursor") {
                    try await scoped(ticket + ["attachments"], page)
                }
            case .evidence:
                let history = cursor.map { [URLQueryItem(name: "history_cursor", value: $0)] } ?? []
                try await detail.addPage("Work & evidence", cursorKey: "next_history_cursor", moreKey: "has_more_records") {
                    try await scoped(ticket + ["context"], history + [.init(name: "detail_level", value: "full")])
                }
                await detail.add("Work health") { try await scoped(ticket + ["health"]) }
            }
        case .triage:
            let result = try await scoped(base + ["triages"], [.init(name: "triage_id", value: id.id),
                                                               .init(name: "include_archived", value: "true")])
            detail.primary = try exact(result["groups"].array.first ?? .null)
            if entry.panel == .history {
                try await detail.addPage("History", cursorKey: "next_cursor") { try await history("triage_id") }
            } else {
                try await detail.addPage("Batches", cursorKey: "next_cursor") {
                    try await scoped(base + ["batches"], [.init(name: "triage_id", value: id.id)] + page)
                }
            }
        case .batch:
            let result = try await scoped(base + ["batches", id.id])
            detail.primary = try exact(result["batch"].fields.isEmpty ? result : result["batch"])
            if result["batch"].fields.isEmpty == false { detail.sections["Batch details"] = result }
        case .epic:
            // The Epic collection's public point selector is its scoped key.
            // Recover the exact ID in bounded pages when the stable link has only an ID.
            var next: String?
            var found: WatchRow?
            for _ in 0..<50 {
                let result = try await fetchEpics(client, project: id.project, cursor: next, generation: generation)
                found = result.rows.first { $0.id == id }
                next = result.next
                if found != nil || next == nil { break }
                if result.reset { throw WatchIssue.stale }
            }
            guard let found else { throw next == nil ? WatchIssue.missing : WatchIssue.unsupported }
            detail.primary = found.value
            let query = WatchQuery(project: id.project, epic: id.id, archived: entry.archived)
            let response = try await client.read(query.request(cursor: cursor, generation: generation))
            let members = try WatchTicketPage(response.decode(WatchValue.self), project: id.project, excluding: [])
            detail.members = members
            detail.next = members.next
        case .project:
            detail.primary = try await scoped(base + ["settings"])
            guard detail.primary["id"].string.opaqueID == id.id.opaqueID else { throw ClientError.invalidResponse }
            await detail.add("Effective rules") { try await scoped(base + ["policy"]) }
            await detail.add("Taxonomy") { try await scoped(base + ["taxonomy"]) }
        case .evidence(let target):
            detail.primary = target.metadata
            await detail.add("Evidence") {
                try await EvidenceReader(client: client).metadata(target, representation: .preview)
            }
        }
        return detail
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
