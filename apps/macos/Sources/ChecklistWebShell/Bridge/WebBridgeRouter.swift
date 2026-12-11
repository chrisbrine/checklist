import Foundation

/// Native work behind the bridge. Implementations keep tokens, refresh credentials and signing keys native.
public protocol WebBridgeBackend: Sendable {
    /// Confirm a paired, current owner session before the page reads anything.
    func bootstrap() async throws
    /// Read one browser application path (`/v1/...`) as an HTTP-shaped reply.
    func read(path: String) async throws -> BridgeReply
    /// Submit one owner command and translate its native receipt into the shared envelope.
    func write(_ command: BridgeWrite) async throws -> BridgeReply
    /// Follow live updates from `cursor`, calling `frame` for each, until cancelled or the stream ends.
    func events(cursor: String?, frame: @escaping @Sendable (BridgeFrame) async -> Void) async throws
}

/// A failure the backend could not express as an HTTP status; the page treats it as a network error.
/// `nativeID` names the native command an ambiguous write may have committed, when one is known.
public struct BridgeUnavailable: Error, Sendable {
    public let nativeID: String?

    public init(nativeID: String? = nil) {
        self.nativeID = nativeID
    }
}

/// Decodes bridge requests, dispatches them to the backend and returns the messages for the page's
/// `__checklistMacBridge.deliver`. `post` sends a message to the page and must be safe to call from any task.
public actor WebBridgeRouter {
    public typealias Post = @Sendable ([String: any Sendable]) async -> Void

    private let backend: any WebBridgeBackend
    private let post: Post
    private var streams: [String: Task<Void, Never>] = [:]

    public init(backend: any WebBridgeBackend, post: @escaping Post) {
        self.backend = backend
        self.post = post
    }

    /// Handle one request decoded from a WKScriptMessage body with `BridgeRequest(message:)`. Callers drop
    /// malformed bodies without a reply because their ID is untrusted.
    public func receive(_ request: BridgeRequest) async {
        switch request.kind {
        case .eventsStart: await start(request)
        case .eventsStop: stop(request.stream ?? "")
        default: await post(Self.sendable(await reply(to: request), id: request.id))
        }
    }

    /// The reply for one bootstrap, read or write request.
    func reply(to request: BridgeRequest) async -> BridgeReply? {
        do {
            switch request.kind {
            case .bootstrap:
                try await backend.bootstrap()
                return BridgeReply(status: 200)
            case .read:
                return try await backend.read(path: request.path ?? "")
            case .write:
                guard let write = request.write else { return nil }
                return try await backend.write(write)
            case .eventsStart, .eventsStop:
                return nil
            }
        } catch let failure as BridgeHTTPFailure {
            return failure.reply
        } catch {
            return nil
        }
    }

    private func start(_ request: BridgeRequest) async {
        let stream = request.id
        await post(Self.sendable(BridgeReply(status: 200), id: stream))
        let backend = backend
        let post = post
        streams[stream] = Task {
            do {
                try await backend.events(cursor: request.cursor) { frame in
                    await post(frame.sendableMessage(stream: stream))
                }
            } catch {}
            await post(["id": stream, "kind": "eventsEnd"])
            self.finished(stream)
        }
    }

    private func finished(_ stream: String) {
        streams[stream] = nil
    }

    /// Stop one event stream; the page has already closed its side.
    func stop(_ stream: String) {
        streams.removeValue(forKey: stream)?.cancel()
    }

    /// Stop every stream, for page teardown.
    public func stopAll() {
        for task in streams.values { task.cancel() }
        streams.removeAll()
    }

    var openStreams: Int { streams.count }

    static func sendable(_ reply: BridgeReply?, id: String) -> [String: any Sendable] {
        guard let reply else { return ["id": id, "error": "unavailable"] }
        var fields: [String: any Sendable] = ["id": id, "status": reply.status]
        if let contentType = reply.contentType { fields["contentType"] = contentType }
        if let body = reply.body { fields["body"] = body }
        return fields
    }
}

/// A definite HTTP outcome from the native service, relayed to the page as its status and error code.
public struct BridgeHTTPFailure: Error, Sendable {
    public let reply: BridgeReply
    /// The native command this refusal belongs to, when one was created in the owner journal.
    public let nativeID: String?
    /// True when the native command reached a terminal refusal receipt (reconciled via GET, never resubmitted).
    public let terminal: Bool

    public init(status: Int, code: String?, nativeID: String? = nil, terminal: Bool = false) {
        reply = .refusal(status, code: code)
        self.nativeID = nativeID
        self.terminal = terminal
    }
}

extension BridgeFrame {
    func sendableMessage(stream: String) -> [String: any Sendable] {
        var frame: [String: any Sendable] = ["type": type]
        if let cursor { frame["cursor"] = cursor }
        if let data { frame["data"] = data }
        return ["id": stream, "kind": "event", "frame": frame]
    }
}
