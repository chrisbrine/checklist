import ChecklistStyle
import Foundation
import Network

public enum LoopbackOAuthError: Error, Equatable, Sendable {
    case listenerFailed, invalidManifestURL, timedOut, stateMismatch, canceled, alreadyCompleted
}

public struct LoopbackOAuthCallback: Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible {
    public let code: String
    public let state: String
    public init(code: String, state: String) { self.code = code; self.state = state }
    public var description: String { "LoopbackOAuthCallback(code: [REDACTED], state: [REDACTED])" }
    public var debugDescription: String { description }
}

public struct LoopbackOAuthSessionInfo: Equatable, Sendable {
    public let launchURL: URL, callbackURL: URL, state: String
    public init(launchURL: URL, callbackURL: URL, state: String) {
        self.launchURL = launchURL; self.callbackURL = callbackURL; self.state = state
    }
}

/// Pure parser & constant-time CSRF state validator for loopback OAuth callbacks (§2.3, §7.1 #4).
public enum LoopbackOAuthValidator {
    public static func randomToken(byteCount: Int = 32) -> String {
        let bytes = (0..<max(16, byteCount)).map { _ in UInt8.random(in: 0...255) }
        var hex = HexCodec.lowerHex(bytes)
        let lengths = [8, 4, 4, 4, 12]; var parts: [String] = []; var idx = 0
        while !hex.isEmpty {
            let take = min(lengths[idx % lengths.count], hex.count)
            parts.append(String(hex.prefix(take))); hex.removeFirst(take); idx += 1
        }
        return parts.joined(separator: "-")
    }

    public static func constantTimeEquals(_ lhs: String, _ rhs: String) -> Bool {
        let a = Array(lhs.utf8), b = Array(rhs.utf8)
        let maxLen = max(a.count, b.count)
        var diff: UInt8 = a.count == b.count ? 0 : 1
        for i in 0..<maxLen { diff |= (i < a.count ? a[i] : 0) ^ (i < b.count ? b[i] : 0) }
        return diff == 0
    }

    public static func parseRequestLine(_ requestText: String) -> (method: String, target: String)? {
        guard let first = requestText.split(separator: "\r\n", maxSplits: 1).first
            ?? requestText.split(separator: "\n", maxSplits: 1).first else { return nil }
        let parts = first.split(separator: " ")
        guard parts.count >= 2 else { return nil }
        return (String(parts[0]), String(parts[1]))
    }

    public static func evaluateCallback(
        target: String,
        expectedPath: String,
        expectedState: String
    ) -> Result<LoopbackOAuthCallback, LoopbackOAuthError>? {
        guard let components = URLComponents(string: "http://127.0.0.1\(target)"),
              components.path == expectedPath else { return nil }
        let items = components.queryItems ?? []
        if let err = items.first(where: { $0.name == "error" })?.value, !err.isEmpty { return .failure(.canceled) }
        guard let state = items.first(where: { $0.name == "state" })?.value,
              constantTimeEquals(state, expectedState) else { return .failure(.stateMismatch) }
        guard let code = items.first(where: { $0.name == "code" })?.value, !code.isEmpty else { return .failure(.canceled) }
        return .success(LoopbackOAuthCallback(code: code, state: state))
    }

    public static func manifestFormHTML(actionURL: URL, manifestJSON: String, state: String? = nil) -> String {
        guard let registration = AppRegistration.trusted(for: actionURL) else { return "" }
        let name = escapeHTML(registration.name), signIn = escapeHTML(registration.signInURL.absoluteString)
        let finalURL = appendingState(state, to: registration.actionURL)
        let action = escapeHTML(finalURL.absoluteString), manifest = escapeHTML(manifestJSON)
        return """
        <!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="referrer" content="no-referrer">
        <title>Checklist · \(name) App</title><style>
        body{color-scheme:light dark;font:17px/1.5 system-ui;max-width:34em;margin:10vh auto;padding:1em}
        button{font:inherit;padding:.5em 1em;border-radius:.5em;cursor:pointer}
        </style></head><body><main>
        <h1>Connect a private \(name) App</h1>
        <p><a href="\(signIn)" target="_blank" rel="noopener noreferrer">Sign in to \(name)</a>
        in a new tab, then return here. Already signed in? Continue below.</p>
        <form method="post" action="\(action)" target="_blank" rel="noopener noreferrer">
        <input type="hidden" name="manifest" value="\(manifest)">
        <button type="submit">Continue to \(name)</button></form>
        <p>If \(name) asks you to sign in or says the configuration is missing, come back here
        after signing in and continue again. Keep Checklist open during setup.</p>
        </main></body></html>
        """
    }

    private static func appendingState(_ state: String?, to url: URL) -> URL {
        guard let state, !state.isEmpty, var comps = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return url }
        var items = (comps.queryItems ?? []).filter { $0.name != "state" }
        items.append(URLQueryItem(name: "state", value: state))
        comps.queryItems = items
        return comps.url ?? url
    }

    private static func escapeHTML(_ text: String) -> String {
        text.replacingOccurrences(of: "&", with: "&amp;")
            .replacingOccurrences(of: "\"", with: "&quot;")
            .replacingOccurrences(of: "<", with: "&lt;")
            .replacingOccurrences(of: ">", with: "&gt;")
    }
}

/// Ephemeral `127.0.0.1` loopback HTTP listener accepting at most one callback with strict state verification.
public final class LoopbackOAuthReceiver: @unchecked Sendable {
    private static let maxRequestBytes = 16 * 1024, headerTerminator = Data("\r\n\r\n".utf8), lineTerminator = Data("\n".utf8)
    private let queue = DispatchQueue(label: "org.checklist.integrations.loopback-oauth"), lock = NSLock()
    private let timeoutSeconds: TimeInterval, startPath: String, callbackPath: String
    public let state: String
    private var listener: NWListener?, manifestHTML: String?, settled = false
    private var continuation: CheckedContinuation<LoopbackOAuthCallback, Error>?, timeoutWork: DispatchWorkItem?

    public init(timeoutSeconds: TimeInterval = 600, state: String? = nil) {
        self.timeoutSeconds = timeoutSeconds
        self.state = state ?? LoopbackOAuthValidator.randomToken(byteCount: 32)
        self.startPath = "/start/\(LoopbackOAuthValidator.randomToken(byteCount: 16))"
        self.callbackPath = "/cb/\(LoopbackOAuthValidator.randomToken(byteCount: 16))"
    }
    deinit { cancel() }

    public func start(manifestActionURL: URL? = nil, manifestJSON: String? = nil) async throws -> LoopbackOAuthSessionInfo {
        if let actionURL = manifestActionURL, let manifestJSON { try updateManifestPage(actionURL: actionURL, manifestJSON: manifestJSON) }
        let params = NWParameters.tcp
        params.requiredLocalEndpoint = NWEndpoint.hostPort(host: .ipv4(.loopback), port: .any)
        let listener = try NWListener(using: params)
        if lock.withLock({ if settled { return true }; self.listener = listener; return false }) { listener.cancel(); throw LoopbackOAuthError.canceled }
        let port = try await waitForListenerPort(listener)
        return LoopbackOAuthSessionInfo(launchURL: URL(string: "http://127.0.0.1:\(port)\(startPath)")!,
                                        callbackURL: URL(string: "http://127.0.0.1:\(port)\(callbackPath)")!, state: state)
    }

    public func updateManifestPage(actionURL: URL, manifestJSON: String) throws {
        guard let manifest = try? JSONSerialization.jsonObject(with: Data(manifestJSON.utf8)) as? [String: Any],
              let value = manifest["url"] as? String, let homepage = URL(string: value),
              homepage.scheme == "https", homepage.host?.isEmpty == false, homepage.user == nil, homepage.password == nil
        else { throw LoopbackOAuthError.invalidManifestURL }
        let html = LoopbackOAuthValidator.manifestFormHTML(actionURL: actionURL, manifestJSON: manifestJSON, state: state)
        guard !html.isEmpty else { throw LoopbackOAuthError.invalidManifestURL }
        lock.withLock { manifestHTML = html }
    }

    public func waitForCallback() async throws -> LoopbackOAuthCallback {
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { registerCallbackWaiter($0) }
        } onCancel: { [weak self] in self?.cancel() }
    }

    private func registerCallbackWaiter(_ cont: CheckedContinuation<LoopbackOAuthCallback, Error>) {
        let immediate: Result<LoopbackOAuthCallback, Error>? = lock.withLock {
            if settled { return .failure(LoopbackOAuthError.alreadyCompleted) }
            if Task.isCancelled { settled = true; return .failure(LoopbackOAuthError.canceled) }
            continuation = cont; return nil
        }
        if let immediate {
            if case .failure(LoopbackOAuthError.canceled) = immediate { stopListener() }
            cont.resume(with: immediate); return
        }
        let work = DispatchWorkItem { [weak self] in self?.finish(with: .failure(LoopbackOAuthError.timedOut)) }
        if lock.withLock({ guard !settled else { return false }; timeoutWork = work; return true }) {
            queue.asyncAfter(deadline: .now() + timeoutSeconds, execute: work)
        }
    }

    public func cancel() { finish(with: .failure(LoopbackOAuthError.canceled)) }

    private func waitForListenerPort(_ listener: NWListener) async throws -> UInt16 {
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { cont in
                let flag = LockedFlag()
                listener.stateUpdateHandler = { Self.handleListenerState($0, listener: listener, flag: flag, continuation: cont) }
                listener.newConnectionHandler = { [weak self] conn in self?.handle(conn) }
                listener.start(queue: queue)
            }
        } onCancel: { [weak self] in listener.cancel(); self?.cancel() }
    }

    private static func handleListenerState(_ state: NWListener.State, listener: NWListener, flag: LockedFlag, continuation: CheckedContinuation<UInt16, Error>) {
        switch state {
        case .ready: if let port = listener.port?.rawValue, flag.claim() { continuation.resume(returning: port) }
        case .failed: if flag.claim() { continuation.resume(throwing: LoopbackOAuthError.listenerFailed) }
        case .cancelled: if flag.claim() { continuation.resume(throwing: LoopbackOAuthError.canceled) }
        default: break
        }
    }

    private func handle(_ connection: NWConnection) { connection.start(queue: queue); receiveRequest(on: connection, buffer: Data()) }

    private func receiveRequest(on connection: NWConnection, buffer: Data) {
        let remaining = Self.maxRequestBytes - buffer.count
        guard remaining > 0 else { sendHTTP(connection, status: "400 Bad Request", body: "Invalid request."); return }
        connection.receive(minimumIncompleteLength: 1, maximumLength: remaining) { [weak self] data, _, isComplete, error in
            guard let self, error == nil else { connection.cancel(); return }
            var combined = buffer; if let data { combined.append(data) }
            if combined.range(of: Self.headerTerminator) != nil || isComplete || combined.count >= Self.maxRequestBytes {
                self.dispatchBufferedRequest(combined, on: connection)
            } else { self.receiveRequest(on: connection, buffer: combined) }
        }
    }

    private func dispatchBufferedRequest(_ data: Data, on connection: NWConnection) {
        guard data.range(of: Self.lineTerminator) != nil, let text = String(data: data, encoding: .utf8),
              let parsed = LoopbackOAuthValidator.parseRequestLine(text), parsed.method == "GET" else {
            sendHTTP(connection, status: "400 Bad Request", body: "Invalid request."); return
        }
        route(parsed.target, on: connection)
    }

    private func route(_ target: String, on connection: NWConnection) {
        if target == startPath, let html = lock.withLock({ manifestHTML }) {
            sendHTTP(connection, status: "200 OK", contentType: "text/html; charset=utf-8", body: html); return
        }
        guard let result = LoopbackOAuthValidator.evaluateCallback(target: target, expectedPath: callbackPath, expectedState: state) else {
            sendHTTP(connection, status: "404 Not Found", body: "Not found."); return
        }
        switch result {
        case .success(let cb): sendHTTP(connection, status: "200 OK", body: "Setup received. You can return to Checklist."); finish(with: .success(cb))
        case .failure(let err):
            sendHTTP(connection, status: err == .stateMismatch ? "400 Bad Request" : "200 OK", body: "You can close this window and return to Checklist.")
            finish(with: .failure(err))
        }
    }

    private func stopListener() { lock.withLock { let c = listener; listener = nil; return c }?.cancel() }

    private func finish(with result: Result<LoopbackOAuthCallback, Error>) {
        let (pending, active): (CheckedContinuation<LoopbackOAuthCallback, Error>?, NWListener?) = lock.withLock {
            guard !settled else { return (nil, nil) }
            settled = true; timeoutWork?.cancel(); timeoutWork = nil
            let next = continuation; continuation = nil; let cur = listener; listener = nil
            return (next, cur)
        }
        active?.cancel(); pending?.resume(with: result)
    }

    private func sendHTTP(_ conn: NWConnection, status: String, contentType: String = "text/plain; charset=utf-8", body: String) {
        let bytes = Data(body.utf8)
        let head = "HTTP/1.1 \(status)\r\nContent-Type: \(contentType)\r\nContent-Length: \(bytes.count)\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
        var payload = Data(head.utf8); payload.append(bytes)
        conn.send(content: payload, completion: .contentProcessed { _ in conn.cancel() })
    }
}

private final class LockedFlag: @unchecked Sendable {
    private let lock = NSLock(); private var used = false
    func claim() -> Bool { lock.withLock { guard !used else { return false }; used = true; return true } }
}
