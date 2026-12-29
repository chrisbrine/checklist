import Foundation

public enum ClientError: Error, Equatable, Sendable {
    case invalidOrigin, invalidRequest, invalidResponse, responseTooLarge
    case trust, offline, identityChanged, pairingRequired, invalidProof, signingLocked, signingUnavailable
    case stale, revoked, reset, transferInterrupted, integrity, journalFull
    case fileStore(Int32)
    case credentialMismatch
    case refused(status: Int, code: String?)
    case ownerProofRefused(String?)
    case outcomeUnknown(String)

    package var isUnavailableProjection: Bool {
        switch self {
        case .refused(404, nil), .refused(404, "NOT_FOUND"), .refused(501, _): true
        default: false
        }
    }

    package static func network(_ error: Error) -> Error {
        if error is CancellationError { return error }
        guard let error = error as? URLError else { return error }
        switch error.code {
        case .serverCertificateHasBadDate, .serverCertificateUntrusted, .serverCertificateHasUnknownRoot,
             .serverCertificateNotYetValid, .clientCertificateRejected: return ClientError.trust
        case .cancelled: return CancellationError()
        default: return ClientError.offline // Cut-off TLS handshake (.secureConnectionFailed) is an outage.
        }
    }
}

public struct ServerOrigin: Hashable, Codable, Sendable, CustomStringConvertible {
    public static let prefilled = "https://checklist.nalgrove.home.arpa:8443"
    public static let defaultTransfer = "https://checklist-objects.nalgrove.home.arpa:9443"
    public let description: String

    public init(_ input: String) throws {
        guard input.utf8.count <= 300, !input.contains("%"),
              let url = URLComponents(string: input), url.scheme?.lowercased() == "https",
              let host = url.host?.lowercased(), !host.isEmpty, url.user == nil, url.password == nil,
              url.path.isEmpty || url.path == "/", url.query == nil, url.fragment == nil,
              url.port.map({ (1...65535).contains($0) }) != false, let range = input.range(of: "://")
        else { throw ClientError.invalidOrigin }
        let authority = input[range.upperBound...].dropLast(url.path == "/" ? 1 : 0)
        let supplied = host + (url.port.map { ":\($0)" } ?? "")
        guard authority.lowercased() == supplied, host.utf8.count <= 253 else { throw ClientError.invalidOrigin }
        if !host.hasPrefix("[") {
            guard host.split(separator: ".", omittingEmptySubsequences: false).allSatisfy({ label in
                (1...63).contains(label.utf8.count) && label.first != "-" && label.last != "-" &&
                    label.utf8.allSatisfy { (97...122).contains($0) || (48...57).contains($0) || $0 == 45 }
            }) else { throw ClientError.invalidOrigin }
        }
        description = "https://" + host + (url.port.flatMap { $0 == 443 ? nil : ":\($0)" } ?? "")
    }

    fileprivate func matches(_ url: URL) -> Bool {
        guard let parts = URLComponents(url: url, resolvingAgainstBaseURL: false),
              parts.user == nil, parts.password == nil, parts.fragment == nil,
              let scheme = parts.scheme, let host = parts.host,
              let target = try? ServerOrigin("\(scheme)://\(host)" + (parts.port.map { ":\($0)" } ?? ""))
        else { return false }
        return self == target
    }

    public init(from decoder: Decoder) throws { try self.init(decoder.singleValueContainer().decode(String.self)) }
    public func encode(to encoder: Encoder) throws { var c = encoder.singleValueContainer(); try c.encode(description) }
}

package struct HTTPReply: Sendable {
    package let response: HTTPURLResponse
    package let body: Data

    package var noStore: Bool {
        response.value(forHTTPHeaderField: "Cache-Control")?.lowercased().split(separator: ",")
            .contains { $0.trimmingCharacters(in: .whitespaces) == "no-store" } ?? false
    }
    package var refusalCode: String? { try? JSONDecoder().decode(Refusal.self, from: body).error.code }
    package func validate() throws {
        guard (200...299).contains(response.statusCode) else { throw ClientError.refused(status: response.statusCode, code: refusalCode) }
    }
    package func data<T: Decodable>(_ type: T.Type) throws -> T {
        try validate()
        guard response.mimeType == "application/json" else { throw ClientError.invalidResponse }
        try CanonicalJSON.validate(body)
        return try JSONDecoder().decode(DataEnvelope<T>.self, from: body).data
    }
    package func privateData<T: Decodable>(_ type: T.Type) throws -> T {
        try validate(); guard noStore else { throw ClientError.invalidResponse }; return try data(type)
    }

    private struct DataEnvelope<T: Decodable>: Decodable { let data: T }
    private struct Refusal: Decodable {
        let error: RefusalDetail
    }
}

private struct RefusalDetail: Decodable { let code: String }

/// Ends the session when no request can use it any more, because a request that starts on an ended session ends the app.
private final class SessionLife: Sendable {
    let session: URLSession
    init(_ session: URLSession) { self.session = session }
    deinit { session.invalidateAndCancel() }
}

package struct HTTPS: Sendable {
    private static let errors = ChunkedHTTPErrors(
        mapTransport: ClientError.network, invalidResponse: ClientError.invalidResponse,
        offline: ClientError.offline, responseTooLarge: ClientError.responseTooLarge
    )
    package let origin: ServerOrigin
    private let life: SessionLife
    private var session: URLSession { life.session }
    private let policy: SessionPolicy

    package init(origin: ServerOrigin, configuration: URLSessionConfiguration = .ephemeral, testRoots: [Data] = []) {
        self.origin = origin
        (configuration.urlCache, configuration.httpCookieStorage, configuration.urlCredentialStorage) = (nil, nil, nil)
        (configuration.httpShouldSetCookies, configuration.waitsForConnectivity) = (false, false)
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        (configuration.timeoutIntervalForRequest, configuration.timeoutIntervalForResource) = (45, 20 * 60)
        policy = SessionPolicy(testRoots: testRoots)
        life = SessionLife(URLSession(configuration: configuration, delegate: policy, delegateQueue: nil))
    }

    package func close() { policy.close(); session.getAllTasks { $0.forEach { $0.cancel() } } }

    package func request(_ method: String, _ path: [String], query: [URLQueryItem] = [], token: String? = nil) throws -> URLRequest {
        guard !path.isEmpty, path.allSatisfy({ part in
            !part.isEmpty && part != "." && part != ".." && !part.utf8.contains(where: { $0 < 32 || $0 == 127 }) &&
                !part.contains("/") && !part.contains("\\") && !part.contains("%")
        }) else { throw ClientError.invalidRequest }
        var components = URLComponents(string: origin.description)!
        components.path = "/" + path.joined(separator: "/")
        if !query.isEmpty { components.queryItems = query; components.percentEncodedQuery = components.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B") }
        guard let url = components.url, url.absoluteString.utf8.count <= 16_384 else { throw ClientError.invalidRequest }
        var request = URLRequest(url: url, timeoutInterval: 30)
        request.httpMethod = method
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        request.setValue("no-store", forHTTPHeaderField: "Cache-Control")
        // Contract (docs/server/cache.md, docs/server/objects.md): API/MCP and transfer-edge require identity encoding.
        request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        if let token { request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
        return request
    }

    package func exchange(_ request: URLRequest, limit: Int? = nil) async throws -> HTTPReply {
        let accumulator = ExchangeAccumulator(limit: limit ?? protocolReplyLimit(for: request), tooLarge: ClientError.responseTooLarge)
        return try await runBuffered(request, transferOrigin: nil,
            onResponse: { try accumulator.prepare(expectedLength: $0.expectedContentLength) },
            onChunk: { try accumulator.append($0) }, finish: { HTTPReply(response: $0, body: accumulator.body) })
    }

    private func protocolReplyLimit(for request: URLRequest) -> Int? {
        let path = request.url?.path ?? ""
        let signed = request.value(forHTTPHeaderField: "Checklist-Command-Admission") != nil
        return signed || (request.httpMethod == "GET" && (path == "/v1/service" || path.hasPrefix("/v1/commands/"))) ? 256 * 1024 : nil
    }

    package func transfer<Result: Sendable>(
        _ request: URLRequest, transferOrigin: ServerOrigin, validateResponse: @escaping @Sendable (HTTPURLResponse) throws -> Void,
        onChunk: @escaping @Sendable (Data) throws -> Void, finish: @escaping @Sendable () throws -> Result
    ) async throws -> Result {
        try await runBuffered(request, transferOrigin: transferOrigin, onResponse: validateResponse, onChunk: onChunk, finish: { _ in try finish() })
    }

    package func openChunks(_ request: URLRequest, transferOrigin: ServerOrigin? = nil) async throws -> HTTPStreamHandle {
        let expectedOrigin = transferOrigin ?? origin
        guard let url = request.url, expectedOrigin.matches(url) else { throw ClientError.invalidOrigin }
        let task = session.dataTask(with: request)
        var continuation: AsyncThrowingStream<Data, any Error>.Continuation?
        let stream = AsyncThrowingStream<Data, any Error> { cont in continuation = cont; cont.onTermination = { _ in task.cancel() } }
        guard let streamContinuation = continuation else { throw ClientError.invalidResponse }
        let receiver = StreamHTTPReceiver(validateResponse: { try Self.checked($0, for: url, origin: expectedOrigin) },
                                          errors: Self.errors, streamContinuation: streamContinuation)
        guard policy.register(receiver, for: task) else { task.cancel(); streamContinuation.finish(throwing: CancellationError()); throw CancellationError() }
        let response = try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { receiver.attachResponse($0); task.resume() }
        } onCancel: { task.cancel() }
        return HTTPStreamHandle(stream: stream, response: response, cancel: { task.cancel() })
    }

    package func upload(_ request: URLRequest, file: URL, origin transferOrigin: ServerOrigin) async throws {
        guard let fileStream = InputStream(url: file) else { throw ClientError.invalidRequest }
        var streaming = request; streaming.httpBodyStream = fileStream
        let counter = UploadReplyCounter(limit: 8192, tooLarge: ClientError.responseTooLarge)
        _ = try await runBuffered(streaming, transferOrigin: transferOrigin, onResponse: {
            try HTTPReply(response: $0, body: Data()).validate()
            guard $0.expectedContentLength <= Int64(counter.limit) else { throw ClientError.responseTooLarge }
        }, onChunk: { try counter.add($0) }, finish: { _ in })
    }

    private func runBuffered<Result: Sendable>(
        _ request: URLRequest, transferOrigin: ServerOrigin?, onResponse: @escaping @Sendable (HTTPURLResponse) throws -> Void,
        onChunk: @escaping @Sendable (Data) throws -> Void, finish: @escaping @Sendable (HTTPURLResponse) throws -> Result
    ) async throws -> Result {
        let expectedOrigin = transferOrigin ?? origin
        guard let url = request.url, expectedOrigin.matches(url) else { throw ClientError.invalidOrigin }
        let task = session.dataTask(with: request)
        let handlers = HTTPBufferedHandlers(validateResponse: { try Self.checked($0, for: url, origin: expectedOrigin) },
                                            onResponse: onResponse, onChunk: onChunk, finish: finish)
        let receiver = BufferedHTTPReceiver(handlers: handlers, errors: Self.errors, cancelTask: { task.cancel() })
        guard policy.register(receiver, for: task) else { task.cancel(); throw CancellationError() }
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { receiver.attach($0); task.resume() }
        } onCancel: { task.cancel() }
    }

    private static func checked(_ response: URLResponse, for url: URL, origin: ServerOrigin) throws -> HTTPURLResponse {
        guard let http = response as? HTTPURLResponse, let received = http.url,
              origin.matches(received), received == url, !(300...399).contains(http.statusCode) || http.statusCode == 304
        else { throw ClientError.invalidResponse }
        if let encoding = http.value(forHTTPHeaderField: "Content-Encoding"), encoding.lowercased() != "identity" { throw ClientError.invalidResponse }
        return http
    }
}
