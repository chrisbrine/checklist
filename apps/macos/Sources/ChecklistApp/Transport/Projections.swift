import Foundation

public struct ProjectionQuery: Sendable {
    public let path: [String]
    public let arguments: [URLQueryItem]
    public let projectID: String?
    public let scopeGeneration: String?
    public let reusable: Bool

    public init(
        _ path: [String], arguments: [URLQueryItem] = [], projectID: String? = nil,
        scopeGeneration: String? = nil, reusable: Bool = true
    ) {
        self.path = path
        self.arguments = arguments
        self.projectID = projectID
        self.scopeGeneration = scopeGeneration
        self.reusable = reusable
    }
}

public struct Projection: Sendable {
    public let body: Data
    public let etag: String?

    public func decode<T: Decodable>(_ data: T.Type) throws -> T {
        try JSONDecoder().decode(Envelope<T>.self, from: body).data
    }

    private struct Envelope<T: Decodable>: Decodable { let data: T }
}

struct QueryIdentity: Hashable {
    let url: URL
    let projectID: String?
    let generation: String?

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.url.absoluteString.opaqueID == rhs.url.absoluteString.opaqueID &&
            lhs.projectID.opaqueID == rhs.projectID.opaqueID && lhs.generation.opaqueID == rhs.generation.opaqueID
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(url.absoluteString.opaqueID)
        hasher.combine(projectID.opaqueID)
        hasher.combine(generation.opaqueID)
    }
}

struct ProjectionKey: Hashable {
    let installation: InstallationScope
    let query: QueryIdentity
}

struct ActiveRead {
    let id: UUID
    let task: Task<HTTPReply, Error>
}

struct ProjectionCache {
    private static let byteLimit = 8 * 1024 * 1024
    private static let entryLimit = 128
    private var entries: [ProjectionKey: Projection] = [:]
    private var usage: [ProjectionKey] = []
    private var bytes = 0

    mutating func value(for key: ProjectionKey) -> Projection? {
        guard let value = entries[key] else { return nil }
        usage.removeAll { $0 == key }
        usage.append(key)
        return value
    }

    mutating func insert(_ value: Projection, for key: ProjectionKey) {
        remove(key)
        let cost = charge(value, key)
        guard cost <= Self.byteLimit else { return }
        while let oldest = usage.first, bytes + cost > Self.byteLimit || usage.count >= Self.entryLimit {
            remove(oldest)
        }
        entries[key] = value
        usage.append(key)
        bytes += cost
    }

    mutating func purge(project: String?) {
        // Installation-wide lists may also contain the affected project.
        for key in usage where key.query.projectID.opaqueID == project.opaqueID || key.query.projectID == nil { remove(key) }
    }

    mutating func remove(_ key: ProjectionKey) {
        guard let value = entries.removeValue(forKey: key) else { return }
        usage.removeAll { $0 == key }
        bytes -= charge(value, key)
    }

    private func charge(_ value: Projection, _ key: ProjectionKey) -> Int {
        // Include spare Data capacity, the full query key, and entry/LRU overhead.
        value.body.count * 2 + key.query.url.absoluteString.utf8.count * 2 + 1024
    }
}

extension String {
    var isStrongChecklistETag: Bool {
        guard first == "\"", last == "\"" else { return false }
        let fields = dropFirst().dropLast().split(separator: "-", omittingEmptySubsequences: false)
        return fields.count == 2 && (fields[0] == "0" || String(fields[0]).isGeneration) && String(fields[1]).isDigest
    }
}

extension ChecklistClient {
    public func read(_ query: ProjectionQuery) async throws -> Projection {
        var (request, key) = try projectionRequest(query)
        let canReuse = query.reusable && (query.projectID == nil || query.scopeGeneration != nil) &&
            !query.arguments.contains { $0.name == "cursor" }
        let cached = canReuse ? cache.value(for: key) : nil
        if let etag = cached?.etag { request.setValue(etag, forHTTPHeaderField: "If-None-Match") }

        return try await exchangeProjection(request, key: key, limit: 256 * 1024) { reply in
            if reply.response.statusCode == 304 {
                guard let cached, !reply.noStore, let etag = reply.response.value(forHTTPHeaderField: "ETag"),
                      etag == cached.etag else {
                    cache.remove(key)
                    throw ClientError.invalidResponse
                }
                return cached
            }
            try reply.validate()
            guard reply.response.mimeType == "application/json" else { throw ClientError.invalidResponse }
            try CanonicalJSON.validate(reply.body)
            let serverTag = reply.response.value(forHTTPHeaderField: "ETag")
            let tag = reply.noStore ? nil : serverTag.flatMap { $0.isStrongChecklistETag ? $0 : nil }
            let result = Projection(body: reply.body, etag: tag)
            if canReuse && tag != nil { cache.insert(result, for: key) }
            else { cache.remove(key) }
            return result
        }
    }

    public func readPlainText(_ query: ProjectionQuery) async throws -> String {
        var (request, key) = try projectionRequest(query)
        request.setValue("text/plain", forHTTPHeaderField: "Accept")
        return try await exchangeProjection(request, key: key, limit: 8 * 1024 * 1024) { reply in
            try reply.validate()
            guard reply.response.statusCode == 200, reply.noStore,
                  reply.response.mimeType == "text/plain", reply.response.textEncodingName?.lowercased() == "utf-8"
            else { throw ClientError.invalidResponse }
            let text = String(decoding: reply.body, as: UTF8.self)
            // Reject decoder repairs and preserve every stored byte, including a leading U+FEFF.
            guard text.utf8.elementsEqual(reply.body) else { throw ClientError.invalidResponse }
            return text
        }
    }

    private func projectionRequest(_ query: ProjectionQuery) throws -> (URLRequest, ProjectionKey) {
        try ensureOpen()
        if let project = query.projectID, deniedProjects.contains(project.opaqueID) { throw ClientError.revoked }
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        let request = try http.request("GET", query.path, query: query.arguments, token: token())
        let key = ProjectionKey(
            installation: scope,
            query: QueryIdentity(url: request.url!, projectID: query.projectID, generation: query.scopeGeneration)
        )
        return (request, key)
    }

    private func exchangeProjection<Result>(
        _ request: URLRequest, key: ProjectionKey, limit: Int, process: (HTTPReply) throws -> Result
    ) async throws -> Result {
        // Only the latest request for an exact projection can publish.
        let requestID = UUID()
        let stamp = authorityStamp
        guard reads[key] != nil || reads.count < 64 else { throw ClientError.stale }
        reads[key]?.task.cancel()
        let task = Task { [http] in try await http.exchange(request, limit: limit) }
        reads[key] = ActiveRead(id: requestID, task: task)
        defer { if reads[key]?.id == requestID { reads[key] = nil } }
        let reply = try await withTaskCancellationHandler {
            try await task.value
        } onCancel: { task.cancel() }
        try checkStamp(stamp)
        let project = key.query.projectID
        guard reads[key]?.id == requestID,
              project.map({ !deniedProjects.contains($0.opaqueID) }) != false else { throw ClientError.stale }
        noteRefusal(reply.response.statusCode, project: project)
        return try process(reply)
    }
}
