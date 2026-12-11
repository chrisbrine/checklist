import ChecklistTransport
import Foundation

/// The bridge backend over native ChecklistTransport. The owner bearer, refresh credential and Secure Enclave
/// signing stay inside `ChecklistClient`; the page receives only projection bodies, refusals and receipts.
public actor NativeWebBackend: WebBridgeBackend {
    private let client: ChecklistClient
    private let submit: BridgeCommandLedger.Submit
    private let recover: BridgeCommandLedger.Recover
    private let ledger = BridgeCommandLedger()
    private var watcher: Task<Void, Never>?
    private var listeners: [UUID: @Sendable (BridgeFrame) async -> Void] = [:]
    private var sequence = 0

    public init(client: ChecklistClient) {
        self.init(client: client, submit: { command, nativeID in
            try await Self.ownerCommand(command, nativeID: nativeID, through: client)
        }, recover: { nativeID, command in
            try await Self.recover(nativeID, command, through: client)
        })
    }

    init(client: ChecklistClient, submit: @escaping BridgeCommandLedger.Submit,
         recover: @escaping BridgeCommandLedger.Recover) {
        self.client = client
        self.submit = submit
        self.recover = recover
    }

    /// Require a bound installation with a live access token, restoring access on a fresh paired launch, and
    /// keep one native live-update watch running for reads and writes.
    public func bootstrap() async throws {
        let client = self.client
        try await Self.establishAccess(
            probe: { try await client.probe() },
            hasAccess: { _ = try await client.currentScope() },
            restore: { try await client.restoreOwnerAccess() }
        )
        if watcher == nil { watcher = Task { await self.watch() } }
    }

    static func establishAccess(
        probe: @Sendable () async throws -> ConnectionProbe,
        hasAccess: @Sendable () async throws -> Void,
        restore: @Sendable () async throws -> Void
    ) async throws {
        let state: ConnectionProbe
        do { state = try await probe() } catch { throw Self.mapped(error) }
        guard state.bound else { throw BridgeHTTPFailure(status: 401, code: nil) }
        guard try await !Self.accessReady(hasAccess) else { return }
        do { try await restore() } catch { throw Self.mapped(error) }
    }

    private static func accessReady(_ check: @Sendable () async throws -> Void) async throws -> Bool {
        do { try await check(); return true }
        catch ClientError.pairingRequired { return false }
        catch { throw Self.mapped(error) }
    }

    /// Forward one browser read to the native owner-authenticated browser projection and return its exact
    /// browser DTO, or the plain message text for a `message_id` read.
    public func read(path: String) async throws -> BridgeReply {
        let route = try NativeProjection.route(path)
        let query = ProjectionQuery(route.path, arguments: route.arguments, reusable: false)
        do {
            _ = try await client.currentScope()
            if route.plainText {
                return BridgeReply(status: 200, contentType: "text/plain; charset=utf-8", body: try await client.readPlainText(query))
            }
            return .json(String(decoding: try await client.read(query).body, as: UTF8.self))
        } catch {
            if let auth = await Self.authLoss(error, through: client) { throw auth }
            throw Self.mapped(error)
        }
    }

    /// Submit one page command at most once per command UUID; see `BridgeCommandLedger`.
    public func write(_ command: BridgeWrite) async throws -> BridgeReply {
        try await ledger.run(command, submit: submit, recover: recover)
    }

    /// Submit through the native owner journal. The page's command UUID names the journal form, so a retry
    /// after an ambiguous native outcome reconciles the same native command instead of creating a second one.
    static func ownerCommand(_ command: BridgeWrite, nativeID: String?, through client: ChecklistClient) async throws -> BridgeCommit {
        let intent = try Self.intent(command)
        var known = nativeID
        do {
            let receipt = try await Self.execute(intent, nativeID: &known, through: client)
            return BridgeCommit(nativeID: receipt.id, reply: try Self.translate(receipt, command))
        } catch let failure as BridgeHTTPFailure {
            throw failure
        } catch let ClientError.outcomeUnknown(existing) {
            throw BridgeUnavailable(nativeID: existing)
        } catch {
            throw Self.mapped(error, nativeID: known)
        }
    }

    private static func execute(_ intent: OwnerIntent, nativeID: inout String?, through client: ChecklistClient) async throws -> CommandReceipt {
        if let existing = nativeID {
            return try await client.retryOwnerCommand(existing, matching: intent) {}
        }
        do {
            return try await client.sendOwnerCommand(intent) {}
        } catch let ClientError.outcomeUnknown(existing) {
            nativeID = existing
            return try await client.retryOwnerCommand(existing, matching: intent) {}
        }
    }

    /// The receipt of a committed native command whose cached reply was dropped, read again from
    /// `GET /v1/commands/{id}`. Preserves non-2xx rejection receipt bodies; auth loss (including a
    /// locally expired or cleared access token, or 401/bare-403 fenced atomically against the request's
    /// authority stamp) becomes 401; any other failure is ambiguous so recovery never submits again.
    static func recover(_ nativeID: String, _ command: BridgeWrite, through client: ChecklistClient) async throws -> BridgeReply {
        let reply: HTTPReply
        do { reply = try await client.fetchCommandReply(nativeID, fenceAuth: true) } catch {
            if let auth = await Self.authLoss(error, nativeID: nativeID, through: client) { throw auth }
            throw BridgeUnavailable(nativeID: nativeID)
        }
        guard let receipt = try? CommandReceipt(reply: reply, id: nativeID, enrollment: false) else {
            throw BridgeUnavailable(nativeID: nativeID)
        }
        return try translate(receipt, command)
    }

    private static func authLoss(_ error: Error, nativeID: String? = nil, through client: ChecklistClient) async -> BridgeHTTPFailure? {
        if let auth = Self.mapped(error, nativeID: nativeID) as? BridgeHTTPFailure, auth.reply.status == 401 {
            return auth
        }
        guard case ClientError.stale? = error as? ClientError else { return nil }
        do {
            _ = try await client.currentScope()
            return nil
        } catch {
            let mapped = Self.mapped(error, nativeID: nativeID) as? BridgeHTTPFailure
            return mapped?.reply.status == 401 ? mapped : nil
        }
    }

    public func events(cursor: String?, frame: @escaping @Sendable (BridgeFrame) async -> Void) async throws {
        let id = UUID()
        listeners[id] = frame
        defer { listeners[id] = nil }
        await frame(BridgeFrame(type: "ready", cursor: nextCursor()))
        while !Task.isCancelled, watcher != nil {
            try await Task.sleep(for: .seconds(30))
        }
    }

    private func nextCursor() -> String {
        sequence += 1
        return "mac-\(sequence)"
    }

    /// Every native invalidation becomes one change frame without data, which makes the page re-read its
    /// visible surfaces through the bridge instead of trusting a translated projection.
    private func publish() async {
        let frame = BridgeFrame(type: "change", cursor: nextCursor())
        for listener in listeners.values { await listener(frame) }
    }

    private func watch() async {
        do {
            try await client.watchWithReconnect(apply: { [weak self] _, _, _ in await self?.publish() }, status: { _ in })
        } catch {}
        watcher = nil
    }

    /// The signed owner intent. `project_id` travels in the HTTP body and stays out of the signed arguments,
    /// as the native command route requires; the page's command UUID alone names the journal form.
    static func intent(_ command: BridgeWrite) throws -> OwnerIntent {
        guard var fields = try JSONSerialization.jsonObject(with: command.arguments) as? [String: Any] else {
            throw BridgeHTTPFailure(status: 400, code: "INVALID_INPUT")
        }
        fields["project_id"] = command.projectID
        let arguments = try JSONSerialization.data(withJSONObject: fields, options: [.sortedKeys, .withoutEscapingSlashes])
        return OwnerIntent(method: command.method.rawValue, target: DraftScope(projectID: command.projectID, form: "web:\(command.commandID)"),
                           arguments: arguments, bodyFields: .init(projectID: true))
    }

    /// The shared receipt envelope for a terminal native receipt, keyed by the page's command UUID.
    static func translate(_ receipt: CommandReceipt, _ command: BridgeWrite) throws -> BridgeReply {
        let body = try JSONSerialization.jsonObject(with: receipt.body) as? [String: Any] ?? [:]
        return try translate(outcome: receipt.outcome, nativeID: receipt.id, body: body, command)
    }

    /// A terminal refusal is a definite 409 bound to its native ID; an accepted or unknown outcome is ambiguous.
    static func translate(outcome: String, nativeID: String, body: [String: Any], _ command: BridgeWrite) throws -> BridgeReply {
        guard ["succeeded", "committed"].contains(outcome) else {
            if !["accepted", "unknown"].contains(outcome) {
                let code = ((body["error"] as? [String: Any])?["code"] as? String)
                    ?? (body["code"] as? String)
                    ?? "REQUEST_CHANGED"
                throw BridgeHTTPFailure(status: 409, code: code, nativeID: nativeID, terminal: true)
            }
            throw BridgeUnavailable(nativeID: nativeID)
        }
        var result = (body["result"] ?? body["data"]) as? [String: Any] ?? [:]
        result["project_id"] = result["project_id"] ?? command.projectID
        let envelope: [String: Any] = ["command_id": command.commandID, "status": "succeeded", "proof_kind": "owner_device",
                                       "result": result]
        let data = try JSONSerialization.data(withJSONObject: envelope, options: [.sortedKeys])
        return .json(String(decoding: data, as: UTF8.self))
    }

    /// Native outcomes as the page's HTTP vocabulary: auth loss is 401, definite refusals keep their status
    /// and code, and anything ambiguous is a network failure that keeps the page's command for retry. A known
    /// native command ID travels with the failure so the ledger keeps reconciling that command.
    static func mapped(_ error: Error, nativeID: String? = nil) -> Error {
        switch error as? ClientError {
        case .refused(let status, let code)?: BridgeHTTPFailure(status: status, code: code, nativeID: nativeID)
        case .pairingRequired?, .revoked?, .credentialMismatch?, .identityChanged?: BridgeHTTPFailure(status: 401, code: nil, nativeID: nativeID)
        case .invalidRequest?: BridgeHTTPFailure(status: 400, code: "INVALID_INPUT", nativeID: nativeID)
        case .responseTooLarge?: BridgeHTTPFailure(status: 413, code: nil, nativeID: nativeID)
        default: BridgeUnavailable(nativeID: nativeID)
        }
    }
}
