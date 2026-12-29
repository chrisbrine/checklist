import CryptoKit
import Foundation

public struct TransferGrant: Sendable {
    public let url: URL; public let scope: InstallationScope; public let projectID: String
    public let bytes: Int64; public let sha256: String; public let expiresAt: Date
    public let headers: [String: String]; public let range: Range<Int64>?; public let objectBytes: Int64?

    public struct Payload: Sendable {
        let bytes: Int64; let sha256: String; let expiresAt: Date; let range: Range<Int64>?; let objectBytes: Int64?
        public init(bytes: Int64, sha256: String, expiresAt: Date, range: Range<Int64>? = nil, objectBytes: Int64? = nil) {
            (self.bytes, self.sha256, self.expiresAt, self.range, self.objectBytes) = (bytes, sha256, expiresAt, range, objectBytes)
        }
    }

    public init(url: URL, scope: InstallationScope, projectID: String, payload: Payload, headers: [String: String] = [:]) {
        (self.url, self.scope, self.projectID, self.headers) = (url, scope, projectID, headers)
        (bytes, sha256, expiresAt, range, objectBytes) = (payload.bytes, payload.sha256, payload.expiresAt, payload.range, payload.objectBytes)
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
        } else if request.value(forHTTPHeaderField: "Range") != nil { throw ClientError.invalidRequest }
        if method == "PUT" {
            guard request.value(forHTTPHeaderField: "Content-Length") == String(bytes),
                  request.value(forHTTPHeaderField: "x-amz-checksum-sha256") != nil else { throw ClientError.invalidRequest }
        }
        return request
    }

    private func validatePath(_ method: String) throws {
        guard bytes >= 0, sha256.isDigest, expiresAt > Date(), expiresAt.timeIntervalSinceNow <= 305, !projectID.isEmpty,
              let parts = URLComponents(url: url, resolvingAgainstBaseURL: false),
              parts.percentEncodedQuery?.isEmpty == false, parts.fragment == nil else { throw ClientError.invalidRequest }
        let segments = parts.percentEncodedPath.split(separator: "/", omittingEmptySubsequences: false)
        guard segments.first == "", segments.dropFirst().allSatisfy({ segment in
            guard let decoded = segment.removingPercentEncoding else { return false }
            return !decoded.isEmpty && decoded != "." && decoded != ".." && !decoded.contains("/") &&
                !decoded.contains("\\") && !decoded.utf8.contains(where: { $0 < 32 || $0 == 127 })
        }) else { throw ClientError.invalidRequest }
        switch (method, Array(segments.dropFirst().prefix(2)), segments.count) {
        case ("PUT", ["checklist-managed", "staging"], 5), ("GET", ["checklist-exports", "portable"], 5),
             ("GET", ["checklist-managed", "projects"], 5...): break
        default: throw ClientError.invalidRequest
        }
    }

    private static func isValidHeaderName(_ name: String) -> Bool {
        !name.isEmpty && name.utf8.allSatisfy { b in
            (48...57).contains(b) || (65...90).contains(b) || (97...122).contains(b) || "!#$%&'*+-.^_`|~".utf8.contains(b)
        }
    }

    private static func isValidHeaderValue(_ value: String, field: String) -> Bool {
        !value.isEmpty && !value.utf8.contains { $0 < 32 || $0 == 127 } && (field != "x-checklist-grant" || value.isWireUUID)
    }

    private func setGrantHeaders(on request: inout URLRequest) throws {
        let grantHeader = "x-checklist-grant"
        let allowed: Set<String> = ["content-length", "range", "content-type", "x-amz-checksum-sha256", "x-amz-content-sha256", grantHeader]
        for (name, value) in headers {
            let field = name.lowercased()
            guard Self.isValidHeaderName(name), allowed.contains(field), request.value(forHTTPHeaderField: name) == nil,
                  Self.isValidHeaderValue(value, field: field) else { throw ClientError.invalidRequest }
            request.setValue(value, forHTTPHeaderField: name)
        }
        guard request.value(forHTTPHeaderField: grantHeader) != nil else { throw ClientError.invalidRequest }
    }

    func validateDownload(_ response: HTTPURLResponse) throws {
        if [401, 403, 404, 410].contains(response.statusCode) { throw ClientError.transferInterrupted }
        guard response.value(forHTTPHeaderField: "Content-Length") == String(bytes),
              response.value(forHTTPHeaderField: "Cache-Control")?.lowercased().split(separator: ",")
                .contains(where: { $0.trimmingCharacters(in: .whitespaces) == "no-store" }) == true
        else { throw ClientError.integrity }
        let contentRange = response.value(forHTTPHeaderField: "Content-Range")
        if let range, let objectBytes {
            guard response.statusCode == 206, contentRange == "bytes \(range.lowerBound)-\(range.upperBound - 1)/\(objectBytes)"
            else { throw ClientError.integrity }
        } else { guard response.statusCode == 200, contentRange == nil else { throw ClientError.integrity } }
    }
}

extension ChecklistClient {
    public func downloadPreview(_ grant: TransferGrant) async throws -> Data {
        guard grant.bytes <= 8 * 1024 * 1024 else { throw ClientError.responseTooLarge }
        return try await queuedTransfer(grant) { http, origin in
            let sink = TransferSink(grant: grant, file: nil)
            return try await http.transfer(try grant.request("GET"), transferOrigin: origin,
                validateResponse: { try grant.validateDownload($0) }, onChunk: { try sink.append($0) }, finish: { try sink.finish() })
        }
    }

    /// Supply an open file in private staging. Publish it only if this call returns successfully.
    public func download(_ grant: TransferGrant, toStagingFile file: FileHandle) async throws {
        try await queuedTransfer(grant) { http, origin in
            guard try file.seekToEnd() == 0 else { throw ClientError.invalidRequest }
            let sink = TransferSink(grant: grant, file: file)
            _ = try await http.transfer(try grant.request("GET"), transferOrigin: origin,
                validateResponse: { try grant.validateDownload($0) }, onChunk: { try sink.append($0) }, finish: { try sink.finish() })
            try file.synchronize()
        }
    }

    public func upload(_ file: URL, with grant: TransferGrant) async throws {
        try await queuedTransfer(grant) { http, origin in
            let request = try grant.request("PUT")
            let handle = try FileHandle(forReadingFrom: file); defer { try? handle.close() }
            var hash = SHA256(), length: Int64 = 0
            while let bytes = try handle.read(upToCount: 64 * 1024), !bytes.isEmpty {
                try Task.checkCancellation()
                guard bytes.count <= grant.bytes - length else { throw ClientError.integrity }
                length += Int64(bytes.count); hash.update(data: bytes)
            }
            guard length == grant.bytes, hash.finalize().lowerHex == grant.sha256 else { throw ClientError.integrity }
            try Task.checkCancellation()
            guard grant.expiresAt > Date() else { throw ClientError.transferInterrupted }
            try await http.upload(request, file: file, origin: origin)
        }
    }

    private func queuedTransfer<T: Sendable>(_ grant: TransferGrant, work: @escaping @Sendable (HTTPS, ServerOrigin) async throws -> T) async throws -> T {
        let stamp = authorityStamp
        return try await transferQueue.run { try await self.runTransfer(grant, stamp: stamp, work: work) }
    }

    private func runTransfer<T: Sendable>(_ grant: TransferGrant, stamp: UUID, work: @escaping @Sendable (HTTPS, ServerOrigin) async throws -> T) async throws -> T {
        if live, service != nil, binding != nil { _ = try token() } else { try await verifyCurrentAuthority() }
        try checkStamp(stamp)
        guard live, !deniedProjects.contains(grant.projectID.opaqueID) else { throw ClientError.stale }
        guard grant.scope == binding?.scope else { throw ClientError.invalidOrigin }
        return try await executeTransfer(grant, stamp: stamp, origin: try resolvedTransferOrigin(), work: work)
    }

    private func resolvedTransferOrigin() throws -> ServerOrigin {
        let advertised = service?.transferOrigin
        if origin.description == ServerOrigin.prefilled {
            let expected = try ServerOrigin(ServerOrigin.defaultTransfer)
            guard advertised == nil || advertised == expected else { throw ClientError.invalidOrigin }
            return expected
        }
        guard let advertised else { throw ClientError.invalidOrigin }
        return advertised
    }

    private func executeTransfer<T: Sendable>(
        _ grant: TransferGrant, stamp: UUID, origin transferOrigin: ServerOrigin, work: @escaping @Sendable (HTTPS, ServerOrigin) async throws -> T
    ) async throws -> T {
        let id = UUID(), client = http
        let transfer = Task.detached {
            try await withThrowingTaskGroup(of: T.self) { group in
                group.addTask { try await work(client, transferOrigin) }
                group.addTask { try await Task.sleep(for: .seconds(15 * 60)); throw ClientError.transferInterrupted }
                defer { group.cancelAll() }
                guard let result = try await group.next() else { throw ClientError.transferInterrupted }
                return result
            }
        }
        transfers[id] = ActiveTransfer(project: grant.projectID, cancel: { transfer.cancel() })
        defer { transfers[id] = nil }
        do {
            let result = try await withTaskCancellationHandler { try await transfer.value } onCancel: { transfer.cancel() }
            try checkStamp(stamp)
            guard transfers[id] != nil, !deniedProjects.contains(grant.projectID.opaqueID) else { throw ClientError.revoked }
            return result
        } catch {
            if deniedProjects.contains(grant.projectID.opaqueID) { throw ClientError.revoked }
            if error is CancellationError || (error as? ClientError) == .offline { throw ClientError.transferInterrupted }
            throw error
        }
    }

    func cancelTransfers(project: String? = nil) { transfers.cancel(project: project) }
}

private final class TransferSink: @unchecked Sendable {
    private let grant: TransferGrant
    private let file: FileHandle?
    private var body = Data(), hash = SHA256(), length: Int64 = 0

    init(grant: TransferGrant, file: FileHandle?) {
        (self.grant, self.file) = (grant, file)
        if file == nil, grant.bytes > 0 { body.reserveCapacity(Int(grant.bytes)) }
    }

    func append(_ chunk: Data) throws {
        guard Int64(chunk.count) <= grant.bytes - length else { throw ClientError.integrity }
        length += Int64(chunk.count); hash.update(data: chunk)
        if let file { try file.write(contentsOf: chunk) } else { body.append(chunk) }
    }

    func finish() throws -> Data {
        guard length == grant.bytes, hash.finalize().lowerHex == grant.sha256 else { throw ClientError.integrity }
        return body
    }
}
