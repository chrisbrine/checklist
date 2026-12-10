import ChecklistTransport
import Foundation
import Observation
#if canImport(ChecklistPreferences)
import ChecklistPreferences
#endif

@MainActor @Observable
final class ConnectionModel {
    var originText: String
    var status = "Enter a server origin to connect."
    var identity: ServiceIdentity?
    var fingerprint: String?
    var approval = ""
    var pairingCode = ""
    var verifiedServer = false
    var busy = false
    var bound = false
    var canReplace = false
    var streamStatus: StreamStatus?
    var orchestrator: Orchestrator?
    var pendingCount = 0
    let credentialsEnabled: Bool
    private(set) var startupPending: Bool
    var settingsClient: ChecklistClient? { streamStatus == .current ? client : nil }

    @ObservationIgnored private let preferences: UserDefaults
    @ObservationIgnored private var client: ChecklistClient?
    @ObservationIgnored weak var watcher: WatchModel?
    @ObservationIgnored weak var inbox: OwnerInboxModel?
    @ObservationIgnored weak var agents: AgentsModel?
    @ObservationIgnored private var watchTask: Task<Void, Never>?
    @ObservationIgnored private var started = false
    @ObservationIgnored var desktopAlerts: DesktopAlertDelivery?
    @ObservationIgnored var alertRefresh: Task<Void, Never>?

    struct Orchestrator: Decodable {
        let label: String?
        let active: Bool
        let sessionID: String

        private enum CodingKeys: String, CodingKey {
            case label, active, sessionID = "session_id"
        }

        var title: String { active ? label ?? sessionID : "\(label ?? sessionID) (inactive)" }
    }

    private struct Designation: Decodable {
        let designation: Orchestrator?
    }

    init(windowSmoke: Bool, preferences: UserDefaults = .standard, client: ChecklistClient? = nil) {
        credentialsEnabled = !windowSmoke
        startupPending = !windowSmoke
        self.preferences = preferences
        self.client = client
        originText = windowSmoke ? ServerOrigin.prefilled : preferences.string(forKey: "serverOrigin") ?? ServerOrigin.prefilled
        if windowSmoke { status = "Window smoke. Pairing is disabled in this bundle." }
    }

    func resume() async {
        guard !started, credentialsEnabled else { return }
        started = true
        startupPending = true
        await connect(initial: true)
    }

    func connect() async { await connect(initial: false) }

    private func connect(initial: Bool) async {
        guard !busy, credentialsEnabled else { return }
        busy = true
        defer {
            busy = false
            if watchTask == nil { startupPending = false }
        }
        do {
            let origin = try ServerOrigin(originText.trimmingCharacters(in: .whitespacesAndNewlines))
            if client?.origin != origin {
                if let client { await reconcilePending(client) }
                await stopWatching()
                await client?.close()
                client = ChecklistClient(origin: origin)
            }
            guard let selected = client else { return }
            originText = origin.description
            if watchTask != nil { watcher?.refresh(); return }
            clearConnection()
            let probe = try await initial ? selected.probeAtLaunch() : selected.probe()
            try Task.checkCancellation()
            preferences.set(origin.description, forKey: "serverOrigin")
            show(probe)
            if probe.bound { startWatching(selected) }
        } catch is CancellationError {
            if initial { started = false }
        } catch { describe(error) }
    }

    func preparePairing() async {
        guard let client, !busy else { return }
        busy = true
        defer { busy = false }
        do {
            fingerprint = try await client.pairingFingerprint()
            status = "Confirm the server ID and full fingerprint with your operator."
        } catch { describe(error) }
    }

    func pair() async {
        guard let client, let identity, verifiedServer, !busy else { return }
        busy = true
        defer {
            pairingCode = ""
            busy = false
        }
        do {
            try await client.pair(
                approvalID: approval.trimmingCharacters(in: .whitespacesAndNewlines),
                code: pairingCode.trimmingCharacters(in: .whitespacesAndNewlines),
                confirmedServerID: identity.serverID
            )
            approval = ""
            fingerprint = nil
            verifiedServer = false
            bound = true
            startWatching(client)
        } catch { describe(error) }
    }

    func loadReplacementIdentity() async {
        guard let client, !busy else { return }
        busy = true
        defer { busy = false }
        do {
            let replacement = try await client.unpairedServiceIdentity()
            identity = replacement
            verifiedServer = false
            status = "Verify the replacement installation with your operator before pairing again."
        } catch { describe(error) }
    }

    func acceptReplacement() async {
        guard let client, let identity, verifiedServer, !busy else { return }
        do {
            busy = true
            defer { busy = false }
            show(try await client.acceptReplacement(confirmed: identity))
            canReplace = false
            verifiedServer = false
        } catch { describe(error) }
    }

    func refreshDesignation() async {
        guard let client, !busy, streamStatus == .current else { return }
        do { try await loadDesignation(client) }
        catch { describe(error) }
    }

    private func show(_ probe: ConnectionProbe) {
        identity = probe.service
        bound = probe.bound
        status = bound ? "Connecting…" : "Pairing required."
    }

    private func clearConnection() {
        watcher?.detach()
        inbox?.clear(resetScope: true)
        agents?.hide()
        identity = nil
        fingerprint = nil
        approval = ""
        pairingCode = ""
        verifiedServer = false
        bound = false
        canReplace = false
        streamStatus = nil
        orchestrator = nil
        pendingCount = 0
    }

    private func startWatching(_ client: ChecklistClient) {
        inbox?.clear(resetScope: true)
        agents?.hide()
        watchTask = Task { [weak self] in
            defer { if self?.client === client { self?.watchTask = nil } }
            do {
                try await client.watchWithReconnect { [weak self] bootstrap, changes, generation in
                    guard let self else { throw CancellationError() }
                    try await self.apply(bootstrap, changes: changes, generation: generation, from: client)
                } status: { [weak self] phase in
                    await self?.update(phase, from: client)
                }
            } catch is CancellationError {
                return
            } catch {
                guard self?.client === client else { return }
                self?.startupPending = false
                self?.describe(error)
            }
        }
    }

    private func stopWatching() async {
        watchTask?.cancel()
        await watchTask?.value
        watchTask = nil
    }

    func apply(
        _ bootstrap: WorkspaceBootstrap?, changes: [ResourceInvalidation],
        generation: ReconciliationGeneration, from client: ChecklistClient
    ) async throws {
        guard self.client === client else { throw CancellationError() }
        let refreshInbox = try inbox?.beginReconciliation(bootstrap: bootstrap != nil, changes: changes,
                                                           generation: generation) == true
        if bootstrap != nil || changes.contains(where: { $0.projectID == nil || $0.entityKind == "orchestrator" }) {
            try await loadDesignation(client, generation: generation)
        }
        try Task.checkCancellation()
        guard self.client === client else { throw CancellationError() }
        try await watcher?.reconcile(bootstrap, changes: changes, generation: generation, client: client)
        if refreshInbox { try await inbox?.read(using: client, generation: generation) }
        try await agents?.reconcile(bootstrap, changes: changes, generation: generation, client: client)
        if bootstrap != nil || !changes.isEmpty {
            let scope = changes.contains(where: { $0.delivery != nil }) ? (try? await client.currentScope()) : nil
            guard self.client === client else { throw CancellationError() }
            try generation.publish { refreshDesktopAlerts(using: client, changes: changes, scope: scope) }
        }
    }

    private func loadDesignation(_ client: ChecklistClient, generation: ReconciliationGeneration? = nil) async throws {
        let response = try await client.read(.init(["v1", "orchestrator"]))
        let designation = try response.decode(Designation.self).designation
        try Task.checkCancellation()
        guard self.client === client else { return }
        if let generation {
            try generation.publish { orchestrator = designation }
        } else {
            orchestrator = designation
        }
    }

    func reconcilePending(_ client: ChecklistClient) async {
        for id in (try? await client.pendingCommandIDs(awaitingReceiptOnly: true)) ?? [] {
            do { _ = try await client.recoverCommand(id) }
            catch ClientError.refused(410, _) { continue }
            catch { break }
        }
        if self.client === client {
            pendingCount = (try? await client.pendingCommandIDs(awaitingReceiptOnly: true).count) ?? 0
        }
    }

    private func update(_ phase: StreamStatus, from client: ChecklistClient) {
        guard self.client === client else { return }
        streamStatus = phase
        forwardStatusToWatcher(phase)
        if phase == .current || phase == .revoked || phase == .authenticationRequired { startupPending = false }
        if phase != .current { clearDesktopAlerts() }
        switch phase {
        case .resynchronizing:
            status = "Resynchronizing…"
        case .current:
            status = "Connected"
            Task { await reconcilePending(client) }
        case .stale: status = "Offline. Displayed information may be out of date."
        case .waitingForReconciliation:
            status = "Waiting for the previous update to finish before reconnecting. Displayed information may be out of date."
        case .revoked:
            orchestrator = nil
            agents?.hide()
            status = "This device’s access was revoked."
        case .authenticationRequired:
            orchestrator = nil
            agents?.hide()
            status = "Checklist is reconnecting."
        }
    }

    private func forwardStatusToWatcher(_ phase: StreamStatus) { if watcher?.status != phase { watcher?.connectionStatus(phase) } }

}

private extension ConnectionModel {
    func describe(_ error: Error) {
        switch error {
        case ClientError.invalidOrigin: status = "Enter an HTTPS origin without a path, login, query or fragment."
        case ClientError.trust: status = "The certificate or server name could not be verified by macOS."
        case ClientError.identityChanged:
            clearDesktopAlerts()
            watcher?.detach()
            agents?.hide()
            streamStatus = nil
            identity = nil
            orchestrator = nil
            bound = false
            fingerprint = nil
            canReplace = true
            status = "The server’s installation identity changed. Verify it with your operator."
        case ClientError.offline: status = "The server is offline or unreachable."
        case ClientError.pairingRequired: status = bound ? "Checklist could not renew this device’s access." : "Pairing required."
        case ClientError.invalidProof: status = "The pairing or authentication proof was invalid."
        case ClientError.signingUnavailable: status = "Checklist could not use this Mac’s Secure Enclave key."
        case ClientError.revoked, ClientError.refused(403, _): status = "Access was refused or revoked."
        case ClientError.fileStore, ClientError.credentialMismatch: status = "Checklist could not use its private credential file."
        case ClientError.refused(let code, _): status = "The server refused the request (HTTP \(code))."
        default: status = "Checklist could not verify the server response."
        }
    }
}
