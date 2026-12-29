import Foundation

public struct ProjectionQuery: Sendable {
    public let path: [String]; public let arguments: [URLQueryItem]
    public let projectID: String?; public let scopeGeneration: String?; public let reusable: Bool
    public init(_ path: [String], arguments: [URLQueryItem] = [], projectID: String? = nil, scopeGeneration: String? = nil, reusable: Bool = true) {
        self.path = path; self.arguments = arguments; self.projectID = projectID; self.scopeGeneration = scopeGeneration; self.reusable = reusable
    }
}

public struct Projection: Sendable {
    public let body: Data
    public let etag: String?
    public func decode(_ data: WatchValue.Type) throws -> WatchValue { try WatchValue.decodeEnvelope(from: body) }
    public func decode<T: Decodable>(_ data: T.Type) throws -> T {
        if T.self == WatchValue.self, let value = try WatchValue.decodeEnvelope(from: body) as? T { return value }
        return try JSONDecoder().decode(Envelope<T>.self, from: body).data
    }
    private struct Envelope<T: Decodable>: Decodable { let data: T }
}

struct QueryIdentity: Hashable {
    let url: URL; let projectID: String?; let generation: String?
    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.url.absoluteString.opaqueID == rhs.url.absoluteString.opaqueID &&
            lhs.projectID.opaqueID == rhs.projectID.opaqueID && lhs.generation.opaqueID == rhs.generation.opaqueID
    }
    func hash(into hasher: inout Hasher) {
        hasher.combine(url.absoluteString.opaqueID); hasher.combine(projectID.opaqueID); hasher.combine(generation.opaqueID)
    }
}

struct ProjectionKey: Hashable { let installation: InstallationScope; let query: QueryIdentity }
struct ActiveRead { let id: UUID; let task: Task<HTTPReply, Error> }

public struct ProjectionCacheMetrics: Sendable, Equatable {
    public let requests: Int; public let revalidated: Int; public let fullReads: Int
    public let bytesReceived: Int; public let bytesSaved: Int; public let entryCount: Int
    public let retainedBytes: Int; public let evictions: Int
    public var hitRate: Double { requests == 0 ? 0 : Double(revalidated) / Double(requests) }
}

struct ProjectionCache {
    private static let byteLimit = 8 * 1024 * 1024
    private static let entryLimit = 128
    private var entries: [ProjectionKey: Projection] = [:]
    private var usage: [ProjectionKey] = []
    private var bytes = 0; private var requests = 0; private var revalidated = 0
    private var fullReads = 0; private var bytesReceived = 0; private var bytesSaved = 0; private var evictions = 0

    var metrics: ProjectionCacheMetrics {
        ProjectionCacheMetrics(requests: requests, revalidated: revalidated, fullReads: fullReads,
                               bytesReceived: bytesReceived, bytesSaved: bytesSaved,
                               entryCount: usage.count, retainedBytes: bytes, evictions: evictions)
    }

    mutating func value(for key: ProjectionKey) -> Projection? {
        guard let value = entries[key] else { return nil }
        usage.removeAll { $0 == key }; usage.append(key); return value
    }

    mutating func recordRevalidated(savedBytes: Int) { requests += 1; revalidated += 1; bytesSaved += savedBytes }
    mutating func recordFullRead(receivedBytes: Int) { requests += 1; fullReads += 1; bytesReceived += receivedBytes }

    mutating func insert(_ value: Projection, for key: ProjectionKey) {
        remove(key)
        let cost = charge(value, key)
        guard cost <= Self.byteLimit else { return }
        while let oldest = usage.first, bytes + cost > Self.byteLimit || usage.count >= Self.entryLimit { remove(oldest); evictions += 1 }
        entries[key] = value; usage.append(key); bytes += cost
    }
    mutating func purge(where predicate: (ProjectionKey) -> Bool) { for key in usage where predicate(key) { remove(key) } }
    mutating func remove(_ key: ProjectionKey) {
        guard let value = entries.removeValue(forKey: key) else { return }
        usage.removeAll { $0 == key }; bytes -= charge(value, key)
    }
    private func charge(_ value: Projection, _ key: ProjectionKey) -> Int { value.body.count * 2 + key.query.url.absoluteString.utf8.count * 2 + 1024 }
}

extension String {
    var isStrongChecklistETag: Bool {
        guard first == "\"", last == "\"" else { return false }
        let fields = dropFirst().dropLast().split(separator: "-", omittingEmptySubsequences: false)
        return fields.count == 2 && (fields[0] == "0" || String(fields[0]).isGeneration) && String(fields[1]).isDigest
    }
}

extension ChecklistClient {
    public func cacheMetrics() -> ProjectionCacheMetrics { cache.metrics }

    public func read(_ query: ProjectionQuery) async throws -> Projection {
        guard let result = try await read(query, allowingAbsent: false) else { throw ClientError.invalidResponse }
        return result
    }
    package func readOrAbsent(_ query: ProjectionQuery) async throws -> Projection? { try await read(query, allowingAbsent: true) }

    private func read(_ query: ProjectionQuery, allowingAbsent: Bool) async throws -> Projection? {
        var (request, key) = try projectionRequest(query)
        let canReuse = query.reusable && (query.projectID == nil || query.scopeGeneration != nil)
        let cached = canReuse ? cache.value(for: key) : nil
        if let etag = cached?.etag { request.setValue(etag, forHTTPHeaderField: "If-None-Match") }
        return try await exchangeProjection(request, key: key) { reply in
            if allowingAbsent, reply.isAuthoritativeCommandAbsence { cache.remove(key); return nil }
            return try decodeProjection(reply, key: key, cached: cached, canReuse: canReuse)
        }
    }

    private func decodeProjection(_ reply: HTTPReply, key: ProjectionKey, cached: Projection?, canReuse: Bool) throws -> Projection {
        if reply.response.statusCode == 304 {
            guard let cached, !reply.noStore, reply.response.value(forHTTPHeaderField: "ETag") == cached.etag else {
                cache.remove(key); throw ClientError.invalidResponse
            }
            cache.recordRevalidated(savedBytes: cached.body.count)
            return cached
        }
        try reply.validate()
        guard reply.response.mimeType == "application/json" else { throw ClientError.invalidResponse }
        try CanonicalJSON.validate(reply.body)
        let tag = strongETag(reply), result = Projection(body: reply.body, etag: tag)
        cache.recordFullRead(receivedBytes: reply.body.count)
        if canReuse && tag != nil { cache.insert(result, for: key) } else { cache.remove(key) }
        return result
    }

    private func strongETag(_ reply: HTTPReply) -> String? {
        guard !reply.noStore, let tag = reply.response.value(forHTTPHeaderField: "ETag"), tag.isStrongChecklistETag else { return nil }
        return tag
    }

    public func readPlainText(_ query: ProjectionQuery) async throws -> String {
        var (request, key) = try projectionRequest(query)
        request.setValue("text/plain", forHTTPHeaderField: "Accept")
        return try await exchangeProjection(request, key: key) { reply in
            try reply.validate()
            guard reply.response.statusCode == 200, reply.noStore,
                  reply.response.mimeType == "text/plain", reply.response.textEncodingName?.lowercased() == "utf-8"
            else { throw ClientError.invalidResponse }
            let text = String(decoding: reply.body, as: UTF8.self)
            guard text.utf8.elementsEqual(reply.body) else { throw ClientError.invalidResponse }
            return text
        }
    }

    private func projectionRequest(_ query: ProjectionQuery) throws -> (URLRequest, ProjectionKey) {
        try ensureOpen()
        if let project = query.projectID, deniedProjects.contains(project.opaqueID) { throw ClientError.revoked }
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        let bearer: String
        do { bearer = try token() } catch ClientError.pairingRequired { throw ClientError.stale }
        let request = try http.request("GET", query.path, query: query.arguments, token: bearer)
        let key = ProjectionKey(installation: scope, query: QueryIdentity(url: request.url!, projectID: query.projectID, generation: query.scopeGeneration))
        return (request, key)
    }

    /// `denied` is the error for a project whose access ended during the read.
    func exchangeProjection<Result>(
        _ request: URLRequest, key: ProjectionKey, limit: Int? = nil, denied: ClientError = .stale,
        process: (HTTPReply) throws -> Result
    ) async throws -> Result {
        let requestID = UUID()
        guard reads[key] != nil || reads.count < 64 else { throw ClientError.stale }
        reads[key]?.task.cancel()
        let task = Task { [http] in try await http.exchange(request, limit: limit) }
        reads[key] = ActiveRead(id: requestID, task: task)
        defer { if reads[key]?.id == requestID { reads[key] = nil } }
        let reply = try await withTaskCancellationHandler { try await task.value } onCancel: { task.cancel() }
        try ensureOpen()
        let project = key.query.projectID
        guard project.map({ !deniedProjects.contains($0.opaqueID) }) != false else { throw denied }
        // This read ended when its reply was already here. A media reader repeats an ended read, so it must not look like a
        // stale answer. The other readers keep that error, because some of them retry only then.
        guard reads[key]?.id == requestID else {
            if ProjectionInvalidationRules.classify(key.query.url).kind == .media { throw CancellationError() }
            throw ClientError.stale
        }
        noteRefusal(reply.response.statusCode, project: project)
        return try process(reply)
    }
}
