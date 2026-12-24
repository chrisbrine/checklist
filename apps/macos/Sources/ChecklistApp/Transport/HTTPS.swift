import Foundation
import os
import Security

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

    static func network(_ error: Error) -> Error {
        if error is CancellationError { return error }
        guard let error = error as? URLError else { return error }
        switch error.code {
        case .serverCertificateHasBadDate, .serverCertificateUntrusted, .serverCertificateHasUnknownRoot,
             .serverCertificateNotYetValid, .clientCertificateRejected:
            return ClientError.trust
        case .cancelled:
            return CancellationError()
        default: // A TLS handshake that was cut off (.secureConnectionFailed) is an outage, not a bad certificate.
            return ClientError.offline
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
              url.port.map({ (1...65535).contains($0) }) != false,
              let range = input.range(of: "://") else { throw ClientError.invalidOrigin }
        let authority = input[range.upperBound...].dropLast(url.path == "/" ? 1 : 0)
        let supplied = host + (url.port.map { ":\($0)" } ?? "")
        guard authority.lowercased() == supplied, host.utf8.count <= 253 else {
            throw ClientError.invalidOrigin
        }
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
    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(description)
    }
}

private final class SessionPolicy: NSObject, URLSessionTaskDelegate, Sendable {
    let testRoots: [Data]
    let isClosed = OSAllocatedUnfairLock(initialState: false)

    init(testRoots: [Data]) { self.testRoots = testRoots }

    /// Runs before the request leaves.
    func urlSession(_ session: URLSession, didCreateTask task: URLSessionTask) { if isClosed.withLock({ $0 }) { task.cancel() } }

    func urlSession(
        _ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) { completionHandler(nil) }

    func urlSession(
        _ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        evaluate(challenge, completionHandler: completionHandler)
    }

    func urlSession(
        _ session: URLSession, didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        evaluate(challenge, completionHandler: completionHandler)
    }

    private func evaluate(
        _ challenge: URLAuthenticationChallenge,
        completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust else {
            completionHandler(.rejectProtectionSpace, nil)
            return
        }
        guard !testRoots.isEmpty, let trust = challenge.protectionSpace.serverTrust else {
            completionHandler(.performDefaultHandling, nil)
            return
        }
        let roots = testRoots.compactMap { SecCertificateCreateWithData(nil, $0 as CFData) }
        guard roots.count == testRoots.count,
              SecTrustSetAnchorCertificates(trust, roots as CFArray) == errSecSuccess,
              SecTrustSetAnchorCertificatesOnly(trust, true) == errSecSuccess,
              SecTrustEvaluateWithError(trust, nil) else {
            // Let the system produce the usual certificate error. The mock roots are
            // private to this session and are never added to the system trust store.
            completionHandler(.performDefaultHandling, nil)
            return
        }
        completionHandler(.useCredential, URLCredential(trust: trust))
    }
}

package struct HTTPReply: Sendable {
    package let response: HTTPURLResponse
    package let body: Data

    var noStore: Bool {
        response.value(forHTTPHeaderField: "Cache-Control")?.lowercased().split(separator: ",")
            .contains { $0.trimmingCharacters(in: .whitespaces) == "no-store" } ?? false
    }

    var refusalCode: String? { try? JSONDecoder().decode(Refusal.self, from: body).error.code }

    func validate() throws {
        guard (200...299).contains(response.statusCode) else {
            throw ClientError.refused(status: response.statusCode, code: refusalCode)
        }
    }

    func data<T: Decodable>(_ type: T.Type) throws -> T {
        try validate()
        guard response.mimeType == "application/json" else { throw ClientError.invalidResponse }
        try CanonicalJSON.validate(body)
        return try JSONDecoder().decode(DataEnvelope<T>.self, from: body).data
    }

    func privateData<T: Decodable>(_ type: T.Type) throws -> T {
        try validate()
        guard noStore else { throw ClientError.invalidResponse }
        return try data(type)
    }

    private struct DataEnvelope<T: Decodable>: Decodable { let data: T }
    struct Refusal: Decodable {
        struct Detail: Decodable { let code: String }
        let error: Detail
    }
}

/// Ends the session when no request can use it any more, because a request that starts on an ended session ends the app.
private final class SessionLife: Sendable {
    let session: URLSession
    init(_ session: URLSession) { self.session = session }
    deinit { session.invalidateAndCancel() }
}

struct HTTPS: Sendable {
    let origin: ServerOrigin
    private let life: SessionLife
    private var session: URLSession { life.session }
    private let policy: SessionPolicy

    // The executable exposes no custom-trust setting.
    init(origin: ServerOrigin, configuration: URLSessionConfiguration = .ephemeral, testRoots: [Data] = []) {
        self.origin = origin
        (configuration.urlCache, configuration.httpCookieStorage, configuration.urlCredentialStorage) = (nil, nil, nil)
        configuration.httpShouldSetCookies = false
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.timeoutIntervalForRequest = 45
        // The watch owns retry timing. A request waiting for a route can outlast the outage.
        configuration.waitsForConnectivity = false
        configuration.timeoutIntervalForResource = 20 * 60
        policy = SessionPolicy(testRoots: testRoots)
        life = SessionLife(URLSession(configuration: configuration, delegate: policy, delegateQueue: nil))
    }

    /// A request that runs ends, and one that starts later never leaves.
    func close() {
        policy.isClosed.withLock { $0 = true }
        session.getAllTasks { $0.forEach { $0.cancel() } }
    }

    func request(_ method: String, _ path: [String], query: [URLQueryItem] = [], token: String? = nil) throws -> URLRequest {
        guard !path.isEmpty, path.allSatisfy({ part in
            !part.isEmpty && part != "." && part != ".." &&
                !part.utf8.contains(where: { $0 < 32 || $0 == 127 }) &&
                !part.contains("/") && !part.contains("\\") && !part.contains("%")
        }) else { throw ClientError.invalidRequest }
        var components = URLComponents(string: origin.description)!
        components.path = "/" + path.joined(separator: "/")
        if !query.isEmpty { components.queryItems = query; components.percentEncodedQuery = components.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B") }
        guard let url = components.url, url.absoluteString.utf8.count <= 16_384 else {
            throw ClientError.invalidRequest
        }
        var request = URLRequest(url: url, timeoutInterval: 30)
        request.httpMethod = method
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        request.setValue("no-store", forHTTPHeaderField: "Cache-Control")
        request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        if let token { request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
        return request
    }

    func exchange(_ request: URLRequest, limit: Int? = nil) async throws -> HTTPReply {
        let limit = limit ?? protocolReplyLimit(for: request)
        let (bytes, response) = try await open(request)
        defer { bytes.task.cancel() }
        if let limit, response.expectedContentLength > Int64(limit) { throw ClientError.responseTooLarge }
        var body = Data()
        do {
            for try await byte in bytes {
                if let limit, body.count >= limit { throw ClientError.responseTooLarge }
                body.append(byte)
            }
            return HTTPReply(response: response, body: body)
        } catch { throw ClientError.network(error) }
    }

    private func protocolReplyLimit(for request: URLRequest) -> Int? {
        let path = request.url?.path ?? ""
        // The receipt envelope applies to signed commands and their status routes.
        let signedCommand = request.value(forHTTPHeaderField: "Checklist-Command-Admission") != nil
        let protocolRead = request.httpMethod == "GET" && (path == "/v1/service" || path.hasPrefix("/v1/commands/"))
        return signedCommand || protocolRead ? 256 * 1024 : nil
    }

    func open(_ request: URLRequest, transferOrigin: ServerOrigin? = nil) async throws -> (URLSession.AsyncBytes, HTTPURLResponse) {
        guard let url = request.url, (transferOrigin ?? origin).matches(url) else {
            throw ClientError.invalidOrigin
        }
        do {
            let (bytes, response) = try await session.bytes(for: request, delegate: policy)
            do { return (bytes, try checked(response, for: url, origin: transferOrigin ?? origin)) }
            catch { bytes.task.cancel(); throw error }
        } catch { throw ClientError.network(error) }
    }

    func upload(_ request: URLRequest, file: URL, origin transferOrigin: ServerOrigin) async throws {
        guard let fileStream = InputStream(url: file) else { throw ClientError.invalidRequest }
        var streaming = request
        streaming.httpBodyStream = fileStream
        let (bytes, response) = try await open(streaming, transferOrigin: transferOrigin)
        defer { bytes.task.cancel() }
        try HTTPReply(response: response, body: Data()).validate()
        guard response.expectedContentLength <= 8192 else { throw ClientError.responseTooLarge }
        var received = 0
        do {
            for try await _ in bytes {
                received += 1
                guard received <= 8192 else { throw ClientError.responseTooLarge }
            }
        } catch { throw ClientError.network(error) }
    }

    private func checked(_ response: URLResponse, for url: URL, origin: ServerOrigin) throws -> HTTPURLResponse {
        guard let http = response as? HTTPURLResponse, let received = http.url,
              origin.matches(received), received == url, !(300...399).contains(http.statusCode) || http.statusCode == 304
        else { throw ClientError.invalidResponse }
        if let encoding = http.value(forHTTPHeaderField: "Content-Encoding"), encoding.lowercased() != "identity" {
            throw ClientError.invalidResponse
        }
        return http
    }
}
