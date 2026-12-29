import ChecklistTransport
import Foundation

/// What every page may ask of the host. All else belongs to the surface of a page.
enum DesktopOperation: String {
    case open, read, subscribe, unsubscribe, failed, openOriginal, range, frame, release, place

    var fields: [String: Int] {
        switch self {
        case .read: ["path": 16_384, "validator": 8_192]
        case .subscribe: ["after": 8_192]
        case .openOriginal: ["path": 8_192]
        case .range: ["handle": 8_192, "offset": 8_192, "length": 8_192]
        case .frame: ["handle": 8_192, "timeUs": 8_192]
        case .release: ["handle": 8_192]
        case .place: ["place": KeptPlace.limit]
        case .open, .unsubscribe, .failed: [:]
        }
    }

    /// Something that belongs to the scope of the page, so it ends when the scope gets smaller.
    var isScoped: Bool { [.read, .openOriginal, .range, .frame].contains(self) }
}

/// Wire values use decimal strings, so 64-bit identifiers, offsets and sequence numbers
/// have identical meanings in JavaScript and both desktop engines.
struct DesktopRequest {
    let number: Int
    let kind: String
    let fields: [String: String]
    /// Nothing for a request of the surface.
    let operation: DesktopOperation?
    let rule: PageRequestRule?

    init(_ body: Any, view: String, after previous: Int, rules: [String: PageRequestRule]) throws {
        guard let values = body as? [String: String], values["view"] == view, values["version"] == "1",
              let number = Int(values["number"] ?? ""), number > previous, number <= 9_007_199_254_740_991,
              let kind = values["operation"] else { throw WatchIssue.denied }
        let operation = DesktopOperation(rawValue: kind), rule = operation == nil ? rules[kind] : nil
        let fields = values.filter { !["version", "view", "number", "operation"].contains($0.key) }
        guard let limits = operation?.fields ?? rule?.fields,
              Set(fields.keys).union(rule?.optional ?? []) == Set(limits.keys),
              fields.allSatisfy({ $0.value.utf8.count <= limits[$0.key] ?? 0 }) else { throw WatchIssue.denied }
        (self.number, self.kind, self.fields) = (number, kind, fields)
        (self.operation, self.rule) = (operation, rule)
    }

    func text(_ field: String) -> String { fields[field] ?? "" }

    func integer(_ field: String, through limit: Int) throws -> Int {
        guard let value = Int(fields[field] ?? ""), (0...limit).contains(value) else { throw WatchIssue.denied }
        return value
    }
}

typealias Wire = [String: any Sendable]

/// What the surface listed when the view began. It cannot list more later.
struct PageRules: Sendable {
    let routes: [PageRoute]
    let replyFields: Set<String>
    let unusedFields: Set<String>
    let cursorNames: [String: String]
    let requests: [String: PageRequestRule]
    private let start: [String: String]

    @MainActor init(_ surface: any PageSurface) {
        (routes, replyFields, unusedFields, cursorNames) = (surface.routes, surface.replyFields, surface.unusedFields, surface.cursorNames)
        (requests, start) = (surface.requests, surface.start)
    }

    func opening(view: String, place: String, capabilities: [String]) -> Wire {
        ["view": view, "version": "1", "start": start, "place": place, "chrome": "host", "actions": [String](),
         "capabilities": capabilities, "requests": requests.keys.sorted(),
         "decoders": ["webCodecs", "rgba8"], "maxTransfers": 2, "maxRange": VerifiedAsset.rangeLimit,
         "maxFrameEdge": DesktopFrame.edge, "maxFrames": 1]
    }
}

/// Where the bytes of a view come from. Only the app fills it, from its client.
struct PageSource: Sendable {
    let fetch: @Sendable (ProjectionQuery) async throws -> (Data, String?)
    var text: @Sendable (ProjectionQuery) async throws -> String = { _ in throw WatchIssue.denied }
    let load: @Sendable (AssetKey, Int64?) async throws -> VerifiedAsset
}

/// The service ended access to one project while it answered.
struct ProjectEnded: Error { let project: String }

/// The transport's projection cache already revalidates with If-None-Match and fences
/// by installation and issuer. A fresh view namespace also fences grant and query.
actor DesktopReads {
    nonisolated let surface: any PageSurface
    nonisolated let scope: PageScope
    private let rules: PageRules
    private let view: String
    private let source: PageSource
    private var projection: DesktopProjection

    init(surface: any PageSurface, rules: PageRules, scope: PageScope, view: String, source: PageSource) {
        (self.surface, self.rules, self.scope) = (surface, rules, scope)
        (self.view, self.source) = (view, source)
        projection = DesktopProjection(fields: rules.replyFields, cursorNames: rules.cursorNames) { [unused = rules.unusedFields] name in
            if !unused.contains(name) { PageLog.leftOut(name) }
        }
    }

    func read(_ path: String, validator: String) async throws -> Wire {
        do { return try await answer(path, validator: validator) }
        catch where Self.isUnusable(error) {
            if let route = try? NativeProjection.route(path, in: rules.routes) { PageLog.unusable(route) }
            throw error
        }
    }

    /// The own checks of the app refused the answer.
    static func isUnusable(_ error: any Error) -> Bool {
        error is PageRefusal || error is DecodingError || (error as? WatchIssue) == .denied
    }

    private func answer(_ path: String, validator: String) async throws -> Wire {
        let (value, address, tag) = try await load(path)
        try await surface.delivered(PageValue(value), for: address)
        // No native headers cross the bridge. A validator is an opaque, view-local digest.
        let etag = tag.map { "\"" + Data((view + "\n" + path + "\n" + $0).utf8).sha256 + "\"" }
        if let etag, validator == etag { return ["status": 304, "etag": etag] }
        var reply: Wire = ["status": 200]
        if case .string(let text) = value {
            reply["body"] = text
            reply["type"] = "text/plain; charset=utf-8"
        } else {
            reply["body"] = String(decoding: try JSONEncoder().encode(["data": value]), as: UTF8.self)
        }
        if let etag { reply["etag"] = etag }
        return reply
    }

    /// The same checks as for the page, for a surface that reads by itself.
    func value(_ address: PageAddress) async throws -> PageValue { try await PageValue(load(address.text).0) }

    private func load(_ path: String) async throws -> (WatchValue, PageAddress, String?) {
        let epoch = scope.epoch
        let route = try NativeProjection.route(path, in: rules.routes), address = PageAddress(path, route: route)
        let project = scope.project(route.project)
        guard epoch == scope.epoch, !scope.projects.isEmpty, route.project == nil || project != nil else {
            throw ClientError.refused(status: 404, code: "NOT_FOUND")
        }
        guard await surface.accepts(address) else {
            PageLog.refused(route)
            throw NativeProjection.invalid
        }
        let query = try ProjectionQuery(route.path, arguments: projection.resolve(route, epoch: epoch),
                                        projectID: project?.id, scopeGeneration: view)
        let (value, tag) = try await fetch(query, route, epoch: epoch)
        try Task.checkCancellation()
        // Access ended during the read. Its rows reach neither the page nor the surface.
        guard epoch == scope.epoch else { throw WatchIssue.stale }
        return (value, address, tag)
    }

    private func fetch(_ query: ProjectionQuery, _ route: NativeProjection.Route, epoch: Int) async throws -> (WatchValue, String?) {
        do {
            if route.plainText { return try await (.string(source.text(query)), nil) }
            let (data, tag) = try await source.fetch(query)
            let owners = query.projectID.map { [$0.opaqueID] } ?? scope.ids
            return try (projection.project(data, query: query, owners: owners, epoch: epoch, fields: route.fields), tag)
        } catch let error as ClientError {
            guard WatchIssue(error) == .denied, let project = query.projectID else { throw error }
            throw ProjectEnded(project: project)
        }
    }
}

/// What the surface holds. It ends with the view.
@MainActor
final class DesktopReader: PageReader {
    weak var files: DesktopFiles?

    func read(_ address: PageAddress) async throws -> PageValue {
        guard let files else { throw PageRefusal() }
        return try await files.reads.value(address)
    }

    func bytes(of file: PageFile) async throws -> PageFileHandle {
        guard let files else { throw PageRefusal() }
        return try await PageFileHandle(asset: files.asset(files.open(file.key)))
    }
}
