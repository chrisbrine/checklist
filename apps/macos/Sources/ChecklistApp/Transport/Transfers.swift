import ChecklistTransferQueue
import CryptoKit
import Foundation

public struct TransferGrant: Sendable {
    public let url: URL
    public let scope: InstallationScope
    public let projectID: String
    public let bytes: Int64
    public let sha256: String
    public let expiresAt: Date
    public let headers: [String: String]
    public let range: Range<Int64>?
    public let objectBytes: Int64?

    public struct Payload: Sendable {
        let bytes: Int64
        let sha256: String
        let range: Range<Int64>?
        let objectBytes: Int64?

        public init(bytes: Int64, sha256: String, range: Range<Int64>? = nil, objectBytes: Int64? = nil) {
            self.bytes = bytes
            self.sha256 = sha256
            self.range = range
            self.objectBytes = objectBytes
        }
    }

    public init(
        url: URL, scope: InstallationScope, projectID: String, payload: Payload, expiresAt: Date,
        headers: [String: String] = [:]
    ) {
        self.url = url
        self.scope = scope
        self.projectID = projectID
        self.bytes = payload.bytes
        self.sha256 = payload.sha256
        self.expiresAt = expiresAt
        self.headers = headers
        self.range = payload.range
        self.objectBytes = payload.objectBytes
    }

    func request(_ method: String) throws -> URLRequest {
        try validatePath(method)
        var request = URLRequest(url: url, timeoutInterval: 45)
        request.httpMethod = method
        request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        request.setValue("no-store", forHTTPHeaderField: "Cache-Control")
        try setGrantHeaders(on: &request)
        if let range {
            guard method == "GET", let objectBytes, range.lowerBound >= 0, range.lowerBound < range.upperBound,
                  range.upperBound <= objectBytes, range.count == bytes, bytes <= 8 * 1024 * 1024,
                  request.value(forHTTPHeaderField: "Range") == "bytes=\(range.lowerBound)-\(range.upperBound - 1)"
            else { throw ClientError.invalidRequest }
        } else if request.value(forHTTPHeaderField: "Range") != nil {
            throw ClientError.invalidRequest
        }
        if method == "PUT" {
            guard request.value(forHTTPHeaderField: "Content-Length") == String(bytes),
                  request.value(forHTTPHeaderField: "x-amz-checksum-sha256") != nil else {
                throw ClientError.invalidRequest
            }
        }
        return request
    }

    private func validatePath(_ method: String) throws {
        guard bytes >= 0, sha256.isDigest, expiresAt > Date(),
              expiresAt.timeIntervalSinceNow <= 305, !projectID.isEmpty,
              let parts = URLComponents(url: url, resolvingAgainstBaseURL: false),
              parts.percentEncodedQuery?.isEmpty == false, parts.fragment == nil else {
            throw ClientError.invalidRequest
        }
        let segments = parts.percentEncodedPath.split(separator: "/", omittingEmptySubsequences: false)
        guard segments.first == "", segments.dropFirst().allSatisfy({ segment in
            guard let decoded = segment.removingPercentEncoding else { return false }
            return !decoded.isEmpty && decoded != "." && decoded != ".." && !decoded.contains("/") &&
                !decoded.contains("\\") && !decoded.utf8.contains(where: { $0 < 32 || $0 == 127 })
        }) else { throw ClientError.invalidRequest }
        switch (method, Array(segments.dropFirst().prefix(2)), segments.count) {
        case ("PUT", ["checklist-managed", "staging"], 5),
             ("GET", ["checklist-exports", "portable"], 5):
            break
        case ("GET", ["checklist-managed", "projects"], 5...):
            break
        default:
            throw ClientError.invalidRequest
        }
    }

    private func setGrantHeaders(on request: inout URLRequest) throws {
        let grantHeader = "x-checklist-grant"
        for (name, value) in headers {
            guard !name.isEmpty, name.utf8.allSatisfy({ byte in
                switch byte {
                case 48...57, 65...90, 97...122: true
                default: "!#$%&'*+-.^_`|~".utf8.contains(byte)
                }
            }) else { throw ClientError.invalidRequest }
            let field = name.lowercased()
            switch field {
            case "content-length", "range", "content-type", "x-amz-checksum-sha256", "x-amz-content-sha256", grantHeader:
                guard request.value(forHTTPHeaderField: name) == nil, !value.isEmpty,
                      !value.utf8.contains(where: { $0 < 32 || $0 == 127 }),
                      field != grantHeader || value.isWireUUID else {
                    throw ClientError.invalidRequest
                }
                request.setValue(value, forHTTPHeaderField: name)
            default:
                throw ClientError.invalidRequest
            }
        }
        guard request.value(forHTTPHeaderField: grantHeader) != nil else { throw ClientError.invalidRequest }
    }

    func validateDownload(_ response: HTTPURLResponse) throws {
        if [401, 403, 404, 410].contains(response.statusCode) { throw ClientError.transferInterrupted }
        guard response.value(forHTTPHeaderField: "Content-Length") == String(bytes),
              response.value(forHTTPHeaderField: "Cache-Control")?.lowercased().split(separator: ",")
                .contains(where: { $0.trimmingCharacters(in: .whitespaces) == "no-store" }) == true else {
            throw ClientError.integrity
        }
        let contentRange = response.value(forHTTPHeaderField: "Content-Range")
        if let range, let objectBytes {
            guard response.statusCode == 206,
                  contentRange == "bytes \(range.lowerBound)-\(range.upperBound - 1)/\(objectBytes)"
            else { throw ClientError.integrity }
        } else {
            guard response.statusCode == 200, contentRange == nil else { throw ClientError.integrity }
        }
    }
}

extension ChecklistClient {
    public func downloadPreview(_ grant: TransferGrant) async throws -> Data {
        guard grant.bytes <= 8 * 1024 * 1024 else { throw ClientError.responseTooLarge }
        return try await queuedTransfer(grant) { http, origin in
            var data = Data()
            for try await chunk in try await Self.downloadChunks(grant, http: http, at: origin) {
                data.append(chunk)
            }
            return data
        }
    }

    /// Supply an open file in private staging. Publish it only if this call returns successfully.
    public func download(_ grant: TransferGrant, toStagingFile file: FileHandle) async throws {
        try await queuedTransfer(grant) { http, origin in
            guard try file.seekToEnd() == 0 else { throw ClientError.invalidRequest }
            for try await chunk in try await Self.downloadChunks(grant, http: http, at: origin) {
                try file.write(contentsOf: chunk)
            }
            try file.synchronize()
        }
    }

    /// The caller supplies the inspected private staging file for the exact grant.
    public func upload(_ file: URL, with grant: TransferGrant) async throws {
        try await queuedTransfer(grant) { http, origin in
            let request = try grant.request("PUT")
            let handle = try FileHandle(forReadingFrom: file)
            defer { try? handle.close() }
            var hash = SHA256()
            var length: Int64 = 0
            while let bytes = try handle.read(upToCount: 64 * 1024), !bytes.isEmpty {
                try Task.checkCancellation()
                guard bytes.count <= grant.bytes - length else { throw ClientError.integrity }
                length += Int64(bytes.count)
                hash.update(data: bytes)
            }
            guard length == grant.bytes, hash.finalize().lowerHex == grant.sha256 else { throw ClientError.integrity }
            try Task.checkCancellation()
            guard grant.expiresAt > Date() else { throw ClientError.transferInterrupted }
            try await http.upload(request, file: file, origin: origin)
        }
    }

    // The sequence reads directly from URLSession. There is no producer queue of
    // unverified preview bytes. A short or changed stream fails before publication.
    private static func downloadChunks(_ grant: TransferGrant, http: HTTPS, at origin: ServerOrigin) async throws
        -> AsyncThrowingStream<Data, Error>
    {
        let request = try grant.request("GET")
        let (bytes, response) = try await http.open(request, transferOrigin: origin)
        do { try grant.validateDownload(response) }
        catch {
            bytes.task.cancel()
            throw error
        }
        let reader = ChunkReader(bytes: bytes, grant: grant)
        return AsyncThrowingStream(unfolding: { try await reader.next() })
    }

    private func queuedTransfer<T: Sendable>(
        _ grant: TransferGrant, work: @escaping @Sendable (HTTPS, ServerOrigin) async throws -> T
    ) async throws -> T {
        let stamp = authorityStamp
        return try await transferQueue.run { try await self.runTransfer(grant, stamp: stamp, work: work) }
    }

    private func runTransfer<T: Sendable>(
        _ grant: TransferGrant, stamp: UUID, work: @escaping @Sendable (HTTPS, ServerOrigin) async throws -> T
    ) async throws -> T {
        try await verifyCurrentAuthority()
        try checkStamp(stamp)
        guard live, !deniedProjects.contains(grant.projectID.opaqueID) else { throw ClientError.stale }
        guard grant.scope == binding?.scope else { throw ClientError.invalidOrigin }
        let advertised = service?.transferOrigin
        let transferOrigin: ServerOrigin
        if origin.description == ServerOrigin.prefilled {
            transferOrigin = try ServerOrigin(ServerOrigin.defaultTransfer)
            guard advertised == nil || advertised == transferOrigin else { throw ClientError.invalidOrigin }
        } else {
            guard let advertised else { throw ClientError.invalidOrigin }
            transferOrigin = advertised
        }
        let id = UUID()
        let client = http
        let transfer = Task.detached {
            try await withThrowingTaskGroup(of: T.self) { group in
                group.addTask { try await work(client, transferOrigin) }
                group.addTask {
                    try await Task.sleep(for: .seconds(15 * 60))
                    throw ClientError.transferInterrupted
                }
                defer { group.cancelAll() }
                guard let result = try await group.next() else { throw ClientError.transferInterrupted }
                return result
            }
        }
        transfers[id] = ActiveTransfer(project: grant.projectID, cancel: { transfer.cancel() })
        defer { transfers[id] = nil }
        do {
            let result = try await withTaskCancellationHandler {
                try await transfer.value
            } onCancel: { transfer.cancel() }
            try checkStamp(stamp)
            guard transfers[id] != nil, !deniedProjects.contains(grant.projectID.opaqueID) else { throw ClientError.revoked }
            return result
        } catch {
            if deniedProjects.contains(grant.projectID.opaqueID) { throw ClientError.revoked }
            if error is CancellationError { throw ClientError.transferInterrupted }
            if (error as? ClientError) == .offline { throw ClientError.transferInterrupted }
            throw error
        }
    }

    func cancelTransfers(project: String? = nil) {
        transfers.cancel(project: project)
    }
}

private actor ChunkReader {
    private var iterator: URLSession.AsyncBytes.AsyncIterator
    private let task: URLSessionTask
    private var hash = SHA256()
    private var length: Int64 = 0
    private let grant: TransferGrant
    private var finished = false

    init(bytes: URLSession.AsyncBytes, grant: TransferGrant) {
        iterator = bytes.makeAsyncIterator()
        task = bytes.task
        self.grant = grant
    }

    deinit { task.cancel() }

    func next() async throws -> Data? {
        if finished { return nil }
        var iterator = iterator
        var data = Data()
        do {
            while data.count < 64 * 1024 {
                guard let byte = try await iterator.next() else {
                    finished = true
                    hash.update(data: data)
                    guard length == grant.bytes, hash.finalize().lowerHex == grant.sha256 else {
                        throw ClientError.integrity
                    }
                    return data.isEmpty ? nil : data
                }
                guard length < grant.bytes else { throw ClientError.integrity }
                length += 1
                data.append(byte)
            }
            self.iterator = iterator
            hash.update(data: data)
            return data
        } catch {
            task.cancel()
            throw ClientError.network(error)
        }
    }
}
