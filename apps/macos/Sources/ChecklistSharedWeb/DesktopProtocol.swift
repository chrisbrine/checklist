import ChecklistTransport
import Foundation

enum DesktopOperation: String {
    case open, read, subscribe, unsubscribe, native, failed, openOriginal, range, frame, release, sheet, select
}

enum MediaSheet: String, Identifiable {
    case reviewTypes, newRound
    var id: Self { self }
}

/// Wire values use decimal strings, so 64-bit identifiers, offsets and sequence numbers
/// have identical meanings in JavaScript and both desktop engines.
struct DesktopRequest {
    let number: Int
    let operation: DesktopOperation
    let fields: [String: String]

    init(_ body: Any, view: String, after previous: Int) throws {
        guard let values = body as? [String: String], values["view"] == view, values["version"] == "1",
              let number = Int(values["number"] ?? ""), number > previous, number <= 9_007_199_254_740_991,
              let operation = DesktopOperation(rawValue: values["operation"] ?? "") else { throw WatchIssue.denied }
        let fields = values.filter { !["version", "view", "number", "operation"].contains($0.key) }
        guard Set(fields.keys) == Self.keys(operation), fields.values.allSatisfy({ $0.utf8.count <= 8192 }) else {
            throw WatchIssue.denied
        }
        self.number = number
        self.operation = operation
        self.fields = fields
    }

    private static func keys(_ operation: DesktopOperation) -> Set<String> {
        switch operation {
        case .read: ["path", "validator"]
        case .subscribe: ["after"]
        case .openOriginal: ["path"]
        case .range: ["handle", "offset", "length"]
        case .frame: ["handle", "timeUs"]
        case .release: ["handle"]
        case .sheet: ["sheet"]
        case .select: ["item"]
        default: []
        }
    }

    func integer(_ field: String, through limit: Int) throws -> Int {
        guard let value = Int(fields[field] ?? ""), (0...limit).contains(value) else { throw WatchIssue.denied }
        return value
    }
}

typealias Wire = [String: any Sendable]

struct DesktopProject: Sendable {
    let id: String
    let name: String
    var selector: String { "p1_" + id.utf8.map { String(format: "%02x", $0) }.joined() }

    func bootstrap(sequence: Int?) throws -> Wire {
        let project: Wire = ["id": id, "selector": selector, "name": name, "tickets_readable": true, "revision": "1"]
        var body: Wire = ["data": ["projects": [project]]]
        if let sequence {
            body["events_covered"] = true
            body["event_cursor"] = "view_\(sequence)"
        }
        return ["status": 200, "body": String(decoding: try JSONSerialization.data(withJSONObject: body), as: UTF8.self)]
    }

    func capabilities(view: String, selection: String) -> Wire {
        ["view": view, "version": "1", "project": id, "selection": selection, "chrome": "host",
         "reads": ["media", "icon", "attachment"], "actions": [String](), "sheets": ["reviewTypes", "newRound"],
         "decoders": ["webCodecs", "rgba8"], "maxTransfers": 2, "maxRange": VerifiedAsset.rangeLimit,
         "maxFrameEdge": DesktopFrame.edge, "maxFrames": 1]
    }
}

/// The transport's projection cache already revalidates with If-None-Match and fences
/// by installation and issuer. A fresh view namespace also fences grant and query.
actor DesktopReads {
    let project: DesktopProject
    let view: String
    private let fetch: @Sendable (ProjectionQuery) async throws -> (Data, String?)
    private var displayed = DisplayedFiles()

    func authorize(_ key: AssetKey) throws -> Int64? { try displayed.authorize(key) }
    func visible(_ id: String) -> Bool {
        displayed.rows.contains { $0["id"].string.opaqueID == id.opaqueID }
    }

    private var cursors: [String: String] = [:]

    init(project: DesktopProject, view: String,
         fetch: @escaping @Sendable (ProjectionQuery) async throws -> (Data, String?)) {
        self.project = project
        self.view = view
        self.fetch = fetch
    }

    func read(_ path: String, validator: String) async throws -> Wire {
        let query = try query(path)
        let (data, tag) = try await fetch(query)
        try Task.checkCancellation()
        // No native headers cross the bridge. A validator is an opaque, view-local digest.
        let etag = tag.map { "\"" + Data((view + "\n" + path + "\n" + $0).utf8).sha256 + "\"" }
        guard let document = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              var value = document["data"] as? [String: Any] else { throw WatchIssue.changed }
        if let cursor = value["next_cursor"] as? String {
            let key = Data((view + cursor).utf8).sha256
            if cursors.count >= 256 { cursors.removeAll() }
            cursors[key] = cursor
            value["next_cursor"] = key
        }
        let bytes = try JSONSerialization.data(withJSONObject: ["data": try Self.safe(value)])
        let decoded = try JSONDecoder().decode(WatchValue.self, from: bytes)["data"]
        guard decoded["project_id"].string.map({ $0.opaqueID == project.id.opaqueID }) != false,
              decoded["rows"].array.allSatisfy({ $0["project_id"].string.opaqueID == project.id.opaqueID })
        else { throw WatchIssue.denied }
        displayed.record(decoded, for: query)
        if let etag, validator == etag { return ["status": 304, "etag": etag] }
        var reply: Wire = ["status": 200, "body": String(decoding: bytes, as: UTF8.self)]
        if let etag { reply["etag"] = etag }
        return reply
    }

    private func query(_ path: String) throws -> ProjectionQuery {
        let route = try NativeProjection.route(path)
        var args = route.arguments
        if route.path.last == "workspace" {
            let prefix = "/v1/workspace?surface=requests&project_id=\(project.selector)&owner_inbox_kind=media&limit=50"
            if path != prefix {
                guard path.hasPrefix(prefix + "&cursor="), let last = args.last, let key = last.value,
                      path == prefix + "&cursor=" + key, let cursor = cursors[key] else { throw WatchIssue.denied }
                args[args.count - 1] = .init(name: "cursor", value: cursor)
            }
        } else {
            guard permits(path, route: route) else { throw WatchIssue.denied }
        }
        return ProjectionQuery(route.path, arguments: args, projectID: project.id, scopeGeneration: view)
    }

    private func permits(_ path: String, route: NativeProjection.Route) -> Bool {
        let base = "/v1/projects/" + project.selector
        let parts = route.path.dropFirst(6)
        return path == base || (path.hasPrefix(base + "/tickets/") && parts.count == 3 &&
            parts.last == "attachments" && route.arguments.isEmpty)
    }

    // Only the reviewed media, project and attachment DTO vocabulary. Unknown
    // fields, including inside arrays, fail closed before any data is published.
    private static func safe(_ value: Any) throws -> Any {
        if let fields = value as? [String: Any] {
            guard fields.keys.allSatisfy(allowed.contains) else { throw WatchIssue.denied }
            return try fields.mapValues(safe)
        }
        if let list = value as? [Any] { return try list.map(safe) }
        return value
    }

    private static let allowed: Set<String> = [
        "schema_version", "project_id", "parent_id", "rows", "item", "has_more", "next_cursor", "id", "selector",
        "name", "revision", "archived", "brief", "pinned_decisions", "text", "icon", "object_id", "version", "sha256",
        "open_count", "snoozed_count", "answered_count", "review_count", "review_type_count", "task_id", "form_revision",
        "kind", "target_id", "round_id", "title", "status", "blocking", "created_at", "originals", "review",
        "reference_id", "filename", "size", "candidate", "reference", "take", "place", "label", "round_title",
        "candidates", "frame_rate", "suggestion", "disposition", "note", "source", "author", "media_type", "display_name",
        "preview_available", "preview", "availability",
    ]
}
