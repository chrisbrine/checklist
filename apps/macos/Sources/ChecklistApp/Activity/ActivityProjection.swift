import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package enum ActivityProjection {
    package static func workspace(project: String?, text: String, cursor: String?,
                                  generation: String?) -> ProjectionQuery {
        var query = DashboardWorkspaceRequest(surface: "activity", project: project)
        query.text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        query.limit = 50
        query.cursor = cursor
        return query.query(generation: generation)
    }

    package static func scopedHistory(project: String, cursor: String?, generation: String?) -> ProjectionQuery {
        var arguments: [URLQueryItem] = [.init(name: "entity", value: "project"), .init(name: "limit", value: "50")]
        if let cursor { arguments.append(.init(name: "cursor", value: cursor)) }
        return .init(["v1", "projects", project, "history"], arguments: arguments,
                     projectID: project, scopeGeneration: generation, reusable: false)
    }
}

package struct ActivityPage: Sendable {
    package let events: [WatchRow]
    package let total: Int64?
    package let next: String?
    package let previous: String?
    package let recordHistoryOnly: Bool

    package init(workspace value: WatchValue, allowed: Set<OpaqueID>) throws {
        let page = try DashboardWorkspacePage(value, surface: "activity", allowed: allowed)
        events = page.rows
        total = page.total
        next = page.next
        previous = page.previous
        recordHistoryOnly = false
    }

    package init(history value: WatchValue, project: String) throws {
        guard case .array(let raw) = value["events"], let hasMore = value["has_more"].bool,
              !hasMore || value["next_cursor"].string?.isEmpty == false else {
            throw ClientError.invalidResponse
        }
        var ids = Set<WatchID>()
        events = try raw.map {
            guard $0["subject"]["id"].string.opaqueID == project.opaqueID,
                  let row = WatchRow($0, project: project), ids.insert(row.id).inserted else {
                throw ClientError.invalidResponse
            }
            return row
        }
        total = nil
        next = hasMore ? value["next_cursor"].string : nil
        previous = nil
        recordHistoryOnly = true
    }

    package func visibleEvents(matching text: String) -> [WatchRow] {
        let term = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard recordHistoryOnly, !term.isEmpty else { return events }
        return events.filter { $0.value.text("kind", "type")?.localizedCaseInsensitiveContains(term) == true }
    }
}

enum ActivityResponse: Sendable {
    case loaded(ActivityPage), empty, needsProject, reset, failed(WatchIssue)

    static func read(scope: DashboardScope, text: String, token: String?, history: Bool) async -> Self {
        let result = await DashboardRead<Self>.fetch(cursor: token) {
            let term = text.trimmingCharacters(in: .whitespacesAndNewlines)
            guard history || (term.utf8.count <= 4_000 && !term.utf8.contains(0)) else {
                throw ClientError.invalidRequest
            }
            return try await fetch(scope: scope, text: term, token: token, history: history)
        }
        switch result {
        case .loaded(let response): return response
        case .empty: return .empty
        case .reset: return .reset
        case .failed(let issue): return .failed(issue)
        }
    }

    private static func fetch(scope: DashboardScope, text: String, token: String?, history: Bool) async throws -> Self {
        if history { return try await readHistory(in: scope, cursor: token) }
        do {
            let query = ActivityProjection.workspace(project: scope.project?.project, text: text, cursor: token,
                                                     generation: scope.generation)
            let value = try await scope.read(query).decode(WatchValue.self)
            return .loaded(try ActivityPage(workspace: value, allowed: scope.allowed))
        } catch where token == nil && DashboardWorkspaceRequest.lacksSurface(error) {
            return try await readHistory(in: scope, cursor: nil)
        }
    }

    private static func readHistory(in scope: DashboardScope, cursor: String?) async throws -> Self {
        guard let project = scope.project?.project else { return .needsProject }
        let query = ActivityProjection.scopedHistory(project: project, cursor: cursor, generation: scope.generation)
        let response = try await scope.read(query)
        let value = try JSONDecoder().decode(WatchValue.self, from: response.body)
        return .loaded(try ActivityPage(history: value, project: project))
    }
}
