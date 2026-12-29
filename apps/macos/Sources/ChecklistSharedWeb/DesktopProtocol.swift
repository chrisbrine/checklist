import ChecklistTransport
import Foundation

/// What every page may ask of the host. All else belongs to the surface of a page.
enum DesktopOperation: String {
    case open, read, forgot, subscribe, unsubscribe, failed, openOriginal, range, frame, release, place

    var fields: [String: Int] {
        switch self {
        case .read: ["path": 16_384, "validator": 8_192]
        case .subscribe, .forgot: ["after": 8_192]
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

/// The transport's projection cache revalidates with If-None-Match keyed by project grant generation
/// and checks the view-local ETag before re-decoding or redelivering unchanged payloads.
actor DesktopReads {
    nonisolated let surface: any PageSurface
    nonisolated let scope: PageScope
    private let rules: PageRules
    private let view: String
    private let source: PageSource
    private var projection: DesktopProjection
    private var deliveredCache: [String: (etag: String, value: WatchValue)] = [:]
    private var deliveredOrder: [String] = []
    private var cacheEpoch = -1
    private(set) var projectCount = 0

    init(surface: any PageSurface, rules: PageRules, scope: PageScope, view: String, source: PageSource) {
        (self.surface, self.rules, self.scope) = (surface, rules, scope)
        (self.view, self.source) = (view, source)
        projection = DesktopProjection(fields: rules.replyFields, cursorNames: rules.cursorNames) { [unused = rules.unusedFields] name in
            if !unused.contains(name) { PageLog.leftOut(name) }
        }
    }

    func read(_ path: String, validator: String) async throws -> Wire {
        let fetched = try await loadRaw(path)
        if fetched.epoch != cacheEpoch { clearDeliveredCache(epoch: fetched.epoch) }
        let etag = fetched.tag.map { "\"" + Data((view + "\n" + path + "\n" + $0).utf8).sha256 + "\"" }
        let cached = cachedValue(path, validator: validator, etag: etag)
        let value: WatchValue
        do {
            value = try cached ?? decodeAndProject(fetched)
            try await surface.delivered(PageValue(value), for: fetched.address)
        } catch where Self.isUnusable(error) {
            PageLog.unusable(fetched.route)
            throw error
        }
        if let etag, cached != nil { return ["status": 304, "etag": etag] }
        if let etag { remember(path, etag: etag, value: value) }
        if let etag, validator == etag { return ["status": 304, "etag": etag] }
        return try encoded(value, etag: etag)
    }

    private func cachedValue(_ path: String, validator: String, etag: String?) -> WatchValue? {
        guard let etag, !validator.isEmpty, validator == etag,
              let prior = deliveredCache[path], prior.etag == etag else { return nil }
        return prior.value
    }

    private func decodeAndProject(_ raw: RawReply) throws -> WatchValue {
        projectCount += 1
        return try project(raw)
    }

    private func clearDeliveredCache(epoch: Int) {
        deliveredCache.removeAll()
        deliveredOrder.removeAll()
        cacheEpoch = epoch
    }

    private func encoded(_ value: WatchValue, etag: String?) throws -> Wire {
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

    /// The own checks of the app refused the answer.
    static func isUnusable(_ error: any Error) -> Bool { error is PageRefusal || error is DecodingError || (error as? WatchIssue) == .denied }

    /// The same checks as for the page, for a surface that reads by itself.
    func value(_ address: PageAddress) async throws -> PageValue { try await PageValue(project(loadRaw(address.text))) }

    private enum RawPayload { case json(Data), text(String) }

    private struct RawReply {
        let epoch: Int
        let route: NativeProjection.Route
        let address: PageAddress
        let query: ProjectionQuery
        let payload: RawPayload
        let tag: String?
    }

    private func loadRaw(_ path: String) async throws -> RawReply {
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
        let generation = scopeGeneration(for: project)
        let query = try ProjectionQuery(route.path, arguments: projection.resolve(route, epoch: epoch),
                                        projectID: project?.id, scopeGeneration: generation)
        let (payload, tag) = try await fetchRaw(query, route)
        try Task.checkCancellation()
        guard epoch == scope.epoch else { throw WatchIssue.stale }
        return RawReply(epoch: epoch, route: route, address: address, query: query, payload: payload, tag: tag)
    }

    private func scopeGeneration(for project: PageProject?) -> String {
        if let project {
            if let grant = project.grantGeneration, !grant.isEmpty { return grant }
            return view
        }
        let list = scope.projects
        guard !list.isEmpty, list.allSatisfy({ !($0.grantGeneration ?? "").isEmpty }) else { return view }
        let joined = list.map { "\($0.id)\0\($0.grantGeneration ?? "")" }.sorted().joined(separator: "\n")
        return Data(joined.utf8).sha256
    }

    private func fetchRaw(_ query: ProjectionQuery, _ route: NativeProjection.Route) async throws -> (RawPayload, String?) {
        do {
            if route.plainText { return try await (.text(source.text(query)), nil) }
            let (data, tag) = try await source.fetch(query)
            return (.json(data), tag)
        } catch let error as ClientError {
            guard WatchIssue(error) == .denied, let project = query.projectID else { throw error }
            throw ProjectEnded(project: project)
        }
    }

    private func project(_ raw: RawReply) throws -> WatchValue {
        switch raw.payload {
        case .text(let text): return .string(text)
        case .json(let data):
            let owners = raw.query.projectID.map { [$0.opaqueID] } ?? scope.ids
            return try projection.project(data, query: raw.query, owners: owners, epoch: raw.epoch, fields: raw.route.fields)
        }
    }

    private func remember(_ path: String, etag: String, value: WatchValue) {
        if deliveredCache[path] == nil {
            if deliveredOrder.count >= 64 { deliveredCache[deliveredOrder.removeFirst()] = nil }
            deliveredOrder.append(path)
        }
        deliveredCache[path] = (etag, value)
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
