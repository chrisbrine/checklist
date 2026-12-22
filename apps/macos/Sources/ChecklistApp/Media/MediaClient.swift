import ChecklistOwner
import ChecklistTransport
import Foundation

struct MediaClient: Sendable {
    let client: ChecklistClient
    let project: String
    var sendChunk: (@Sendable (MediaReservedChunk) async throws -> Void)? = nil
    /// Off for the project's count, which joins the next change instead.
    var repeatsReads = true

    func query(_ name: String, _ fields: [String: WatchValue] = [:]) async throws -> WatchValue {
        try await projection(name, fields).decode(WatchValue.self)
    }

    func projection(_ name: String, _ fields: [String: WatchValue] = [:], reusable: Bool = false) async throws -> Projection {
        let arguments = try MediaQueryWire.arguments(for: name, fields: fields)
        return try await read(.init(
            ["v1", "queries", name], arguments: [URLQueryItem(name: "project_id", value: project)] + arguments,
            projectID: project, scopeGeneration: OwnerReadNamespace.current ?? (reusable ? name : nil), reusable: reusable
        ))
    }

    /// A media change, or the same read of another window, can end a running read. While the caller still waits, it runs
    /// again, under a name of its own so that two windows cannot keep ending each other's reads.
    func read(_ query: ProjectionQuery) async throws -> Projection {
        var next = query
        while true {
            do { return try await client.read(next) }
            catch is CancellationError where repeatsReads && !Task.isCancelled {
                next = .init(query.path, arguments: query.arguments, projectID: query.projectID,
                             scopeGeneration: UUID().uuidString, reusable: false)
            }
        }
    }

    func exact(_ route: MediaDetailRoute) async throws -> WatchValue {
        try await detail(route, reusable: false).value
    }

    func detail(_ route: MediaDetailRoute, reusable: Bool) async throws -> MediaProjection {
        let response = try await projection(route.method, route.fields, reusable: reusable)
        let value = try response.decode(WatchValue.self)
        guard value["project_id"].string.opaqueID == project.opaqueID,
              value["id"].string.opaqueID == route.id.opaqueID,
              route.round.map({ $0.opaqueID == value["round_id"].string.opaqueID }) ?? true else {
            throw WatchIssue.changed
        }
        return .init(value: value, etag: response.etag)
    }

    func roundHeader(_ id: String) async throws -> MediaProjection? {
        do {
            return try await detail(.roundHeader(id), reusable: true)
        } catch let error as ClientError where error.isUnavailableProjection {
            return nil
        }
    }
}

struct MediaProjection: Sendable {
    let value: WatchValue
    let etag: String?
}

enum MediaDetailRoute: Sendable {
    case type(String), roundHeader(String), item(round: String, id: String)

    var method: String {
        switch self {
        case .type: "media_type_get"
        case .roundHeader: "media_round_header"
        case .item: "media_item_get"
        }
    }

    var fields: [String: WatchValue] {
        switch self {
        case .type(let id): ["type_id": .string(id)]
        case .roundHeader(let id): ["round_id": .string(id)]
        case .item(let round, let id): ["round_id": .string(round), "item_id": .string(id)]
        }
    }

    var id: String {
        switch self {
        case .type(let id), .roundHeader(let id), .item(_, let id): id
        }
    }

    var round: String? {
        if case .item(let round, _) = self { return round }
        return nil
    }
}

struct MediaCommand: Sendable {
    let title: String
    let method: String
    let subject: String
    let fields: [String: WatchValue]
    var verify: @Sendable () async throws -> Void = {}

    func action(using api: MediaClient) throws -> OwnerAction {
        try OwnerAction(method, project: api.project, subject: subject, fields: fields, verify: verify)
    }
}

enum MediaRoundState: String, CaseIterable {
    case draft, open, closed, canceled, archived
}

extension MediaRoundState: Identifiable {
    var id: String { rawValue }
}

enum MediaDisposition: String, CaseIterable, Identifiable {
    case pending, accepted, stale, changesRequested = "changes_requested", needsLook = "needs_look", excluded

    var id: String { rawValue }
}

struct MediaRow: Identifiable, Equatable, Sendable {
    let id: String
    let record: WatchValue

    init(_ record: WatchValue, key: String = "id") throws {
        id = try record.requiredText(key)
        self.record = record
    }

    var title: String { record.text("title") ?? id }
}

struct MediaPage {
    let rows: [MediaRow]
    let next: String?
    let counts: [String: WatchValue]

    init(_ result: WatchValue, round: String) throws {
        guard result["round_id"].string.opaqueID == round.opaqueID,
              let more = result["has_more"].bool else { throw ClientError.invalidResponse }
        rows = try result.requireArray("rows").map { try MediaRow($0) }
        next = result["next_cursor"].string
        counts = result["counts"].fields
        guard Set(rows.map { $0.id.opaqueID }).count == rows.count,
              more == (next?.isEmpty == false), !more || !rows.isEmpty else {
            throw ClientError.invalidResponse
        }
    }
}

func mediaTitle(_ raw: String) -> String {
    raw.replacingOccurrences(of: "_", with: " ").capitalized
}
