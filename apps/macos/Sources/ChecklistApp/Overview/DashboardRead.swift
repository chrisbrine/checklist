import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

/// The displayed scope and every request come from the same authorized roster.
struct DashboardScope: Sendable {
    struct Stamp: Equatable, Sendable {
        let connection: ObjectIdentifier
        let selection: WatchID?
        let grants: [OpaqueID: OpaqueID]
    }

    let client: ChecklistClient
    let project: WatchID?
    let projects: [WatchRow]
    let windowID: UUID
    let invalidation: UUID

    @MainActor init?(watcher: WatchModel, project: WatchID?, windowID: UUID, allowArchived: Bool = false) {
        guard watcher.status == .current, let client = watcher.client,
              let roster = watcher.projects.value else { return nil }
        let projects = roster.filter {
            if let project { return $0.id == project && (allowArchived || $0.value["archived"].bool != true) }
            return $0.value["archived"].bool != true
        }
        guard project == nil || projects.count == 1 else { return nil }
        self.client = client
        self.project = project
        self.projects = projects
        self.windowID = windowID
        invalidation = watcher.invalidationID
    }

    var stamp: Stamp {
        let grants = projects.reduce(into: [OpaqueID: OpaqueID]()) {
            $0[$1.id.project.opaqueID] = ($1.value["grant_generation"].display ?? "").opaqueID
        }
        return Stamp(connection: ObjectIdentifier(client), selection: project, grants: grants)
    }

    var generation: String? { project.flatMap { _ in projects.first?.value["grant_generation"].display } }

    func read(_ query: ProjectionQuery) async throws -> Projection {
        try await client.read(query.forWorkspaceReader(windowID))
    }

    var allowed: Set<OpaqueID> { Set(projects.map { $0.id.project.opaqueID }) }
}

package struct DashboardWorkspaceRequest {
    package let surface: String
    package var project: String?
    package var text = ""
    package var since: String?
    package var cursor: String?
    package var limit: Int?

    package init(surface: String, project: String? = nil) {
        self.surface = surface
        self.project = project
    }

    package func query(generation: String? = nil) -> ProjectionQuery {
        var arguments: [URLQueryItem] = [.init(name: "surface", value: surface)]
        if let project { arguments.append(.init(name: "project_id", value: project)) }
        if !text.isEmpty { arguments.append(.init(name: "text", value: text)) }
        if let since { arguments.append(.init(name: "since", value: since)) }
        if let cursor { arguments.append(.init(name: "cursor", value: cursor)) }
        if let limit { arguments.append(.init(name: "limit", value: String(limit))) }
        return .init(["v1", "workspace"], arguments: arguments, projectID: project,
                     scopeGeneration: generation, reusable: false)
    }

    package static func lacksSurface(_ error: any Error) -> Bool {
        if case ClientError.refused(400, "INVALID_INPUT") = error { return true }
        return false
    }
}

enum DashboardRead<Value: Sendable>: Sendable {
    case loaded(Value), empty, reset, failed(WatchIssue)

    static func fetch(cursor: String?, operation: () async throws -> Value) async -> Self {
        do {
            let value = try await operation()
            try Task.checkCancellation()
            return .loaded(value)
        } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            return .reset
        } catch let error as ClientError where error.isUnavailableProjection {
            return .empty
        } catch is CancellationError {
            return .failed(.stale)
        } catch {
            return .failed(WatchIssue(error))
        }
    }
}

package struct DashboardWorkspacePage: Sendable {
    package let rows: [WatchRow]
    package let total: Int64
    package let next: String?
    package let previous: String?

    package init(_ value: WatchValue, surface: String, allowed: Set<OpaqueID>) throws {
        guard value["workspace_version"].integer == 1, value["surface"].string == surface,
              case .array(let raw) = value["rows"], let total = value["total"].integer,
              total >= raw.count, let more = value["has_more"].bool else {
            throw ClientError.invalidResponse
        }
        let next = value["next_cursor"].string
        let previous = value["previous_cursor"].string
        guard more == (next != nil), next?.isEmpty != true, previous?.isEmpty != true else {
            throw ClientError.invalidResponse
        }
        rows = try Self.scopedRows(raw, allowed: allowed)
        if surface == OverviewGroup.projectCounts.rawValue, !rows.allSatisfy(Self.validProjectCount) {
            throw ClientError.invalidResponse
        }
        self.total = total
        self.next = next
        self.previous = previous
    }

    private static func validProjectCount(_ row: WatchRow) -> Bool {
        row.id.id.opaqueID == row.id.project.opaqueID && (row.value["ticket_count"].integer ?? -1) >= 0
    }

    static func scopedRows(_ values: [WatchValue], allowed: Set<OpaqueID>) throws -> [WatchRow] {
        var seen = Set<WatchID>()
        return try values.map {
            guard let row = WatchRow($0), allowed.contains(row.id.project.opaqueID), seen.insert(row.id).inserted else {
                throw ClientError.invalidResponse
            }
            return row
        }
    }
}

func dashboardDate(_ input: String?) -> Date? {
    guard let input else { return nil }
    let fractional = Date.ISO8601FormatStyle(includingFractionalSeconds: true)
    return (try? fractional.parse(input)) ?? (try? Date.ISO8601FormatStyle().parse(input))
}

func dashboardLabel(_ value: String) -> String {
    value.replacingOccurrences(of: "_", with: " ").capitalized
}
