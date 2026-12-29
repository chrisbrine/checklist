import ChecklistNeedsYou
import ChecklistOwner
import ChecklistPreferences
import ChecklistSharedWeb
import ChecklistTransport
import ChecklistWatchCore
import Foundation
import Observation

package struct ConnectionOrchestrator: Decodable, Equatable, Sendable {
    package let label: String?
    package let active: Bool
    package let sessionID: String
    private enum CodingKeys: String, CodingKey { case label, active, sessionID = "session_id" }
    package var title: String { active ? label ?? sessionID : "\(label ?? sessionID) (inactive)" }
}

private struct ConnectionDesignation: Decodable { let designation: ConnectionOrchestrator? }

@MainActor @Observable
package final class ConnectionModel {
    package typealias Orchestrator = ConnectionOrchestrator

    package let desktopEvents = DesktopEvents()
    package var originText: String { didSet { if originText != oldValue { stopAutomaticRetries() } } }
    package var status = "Enter a server origin to connect."
    package var identity: ServiceIdentity?
    package var fingerprint: String?
    package var approval = ""
    package var pairingCode = ""
    package var verifiedServer = false
    package var busy = false
    package var retryingAutomatically = false
    package var bound = false
    package var canReplace = false
    package var streamStatus: StreamStatus?
    package var orchestrator: Orchestrator?
    package var pendingCount = 0
    package var pendingNotice: String?
    package let credentialsEnabled: Bool
    package var startupPending: Bool
    package var settingsClient: ChecklistClient? { streamStatus == .current ? client : nil }
    package var retryOnWake: Bool { retryOrigin != nil }

    @ObservationIgnored private let preferences: UserDefaults
    @ObservationIgnored package var client: ChecklistClient?
    @ObservationIgnored package weak var watcher: WatchModel?
    @ObservationIgnored package weak var inbox: OwnerInboxModel?
    @ObservationIgnored package var watchTask: Task<Void, Never>?
    @ObservationIgnored private var started = false
    @ObservationIgnored package var retryOrigin: ServerOrigin?
    @ObservationIgnored package var retryTask: Task<Void, Never>?
    @ObservationIgnored package var automaticRetryTask: Task<Void, Never>?
    @ObservationIgnored package var connectGeneration: UInt64 = 0
    @ObservationIgnored package let retryDelay: Duration
    @ObservationIgnored package var desktopAlerts: DesktopAlertDelivery?
    @ObservationIgnored package var alertRefresh: Task<Void, Never>?
    @ObservationIgnored package var reconcilingPending = false
    @ObservationIgnored package var pendingReconcileAgain = false
    @ObservationIgnored private var pendingObserver: PendingNotificationToken?
    @ObservationIgnored private var wakeObserver: ConnectionWakeObserver?

    package init(
        windowSmoke: Bool, preferences: UserDefaults = .standard, client: ChecklistClient? = nil,
        wakeNotifications: [(NotificationCenter, Notification.Name)]? = nil, retryDelay: Duration = .seconds(10)
    ) {
        credentialsEnabled = !windowSmoke; startupPending = !windowSmoke
        self.preferences = preferences; self.client = client; self.retryDelay = retryDelay
        originText = windowSmoke ? ServerOrigin.prefilled : preferences.string(forKey: "serverOrigin") ?? ServerOrigin.prefilled
        if windowSmoke { status = "Window smoke. Pairing is disabled in this bundle." }
        pendingObserver = observePendingChanges()
        if credentialsEnabled {
            wakeObserver = ConnectionWakeObserver(centers: wakeNotifications ?? ConnectionWakeObserver.defaultNotifications) {
                [weak self] in self?.handleWake()
            }
        }
    }

    package func resume() async {
        guard !started, credentialsEnabled else { return }
        started = true; startupPending = true; await connectManual(target: nil, initial: true)
    }
    package func connect() async { await connectManual(target: nil, initial: false) }
    package func connect(to origin: ServerOrigin) async { await connectManual(target: origin, initial: false) }

    private func connectManual(target: ServerOrigin?, initial: Bool) async {
        guard !busy, credentialsEnabled else { return }
        stopAutomaticRetries(); busy = true
        defer { busy = false; if watchTask == nil { startupPending = false } }
        var parsed = target
        do {
            let origin = try resolveOrigin(target); parsed = origin
            guard let selected = await selectClient(for: origin) else { return }
            if target == nil { originText = origin.description }
            if watchTask != nil { await refreshOrWake(selected); return }
            if target == nil { clearConnection() }
            try await finishProbe(selected, origin: origin, initial: initial)
        } catch is CancellationError { if initial { started = false } }
        catch { noteConnectFailure(error, origin: parsed) }
    }
    package func preparePairing() async {
        guard let client, !busy else { return }
        busy = true; defer { busy = false }
        do { fingerprint = try await client.pairingFingerprint(); status = "Confirm the server ID and full fingerprint with your operator." }
        catch { describe(error) }
    }
    package func pair() async {
        guard let client, let identity, verifiedServer, !busy else { return }
        busy = true; defer { pairingCode = ""; busy = false }
        do {
            try await client.pair(
                approvalID: approval.trimmingCharacters(in: .whitespacesAndNewlines),
                code: pairingCode.trimmingCharacters(in: .whitespacesAndNewlines),
                confirmedServerID: identity.serverID
            )
            (approval, fingerprint, verifiedServer, bound) = ("", nil, false, true); startWatching(client)
        } catch { describe(error) }
    }
    package func loadReplacementIdentity() async {
        guard let client, !busy else { return }
        busy = true; defer { busy = false }
        do { identity = try await client.unpairedServiceIdentity(); verifiedServer = false; status = "Verify the replacement installation with your operator before pairing again." }
        catch { describe(error) }
    }
    package func acceptReplacement() async {
        guard let client, let identity, verifiedServer, !busy else { return }
        busy = true; defer { busy = false }
        do { show(try await client.acceptReplacement(confirmed: identity)); (canReplace, verifiedServer) = (false, false) }
        catch { describe(error) }
    }
    package func refreshDesignation() async {
        guard let client, !busy, streamStatus == .current else { return }
        do { try await loadDesignation(client) } catch { describe(error) }
    }
    package func show(_ probe: ConnectionProbe) {
        (identity, bound, status) = (probe.service, probe.bound, probe.bound ? "Connecting…" : "Pairing required.")
    }
    package func clearConnection() {
        watcher?.detach(); inbox?.clear(resetScope: true)
        (identity, fingerprint, approval, pairingCode) = (nil, nil, "", "")
        (verifiedServer, bound, canReplace, streamStatus, orchestrator) = (false, false, false, nil, nil)
        (pendingCount, pendingNotice) = (0, nil)
    }
    package func startWatching(_ client: ChecklistClient) {
        inbox?.clear(resetScope: true)
        watchTask = Task { [weak self] in await self?.runWatchLoop(client) }
    }
    private func runWatchLoop(_ client: ChecklistClient) async {
        defer { if self.client === client { watchTask = nil } }
        do {
            try await client.watchWithReconnect { [weak self] bootstrap, changes, generation in
                guard let self else { throw CancellationError() }
                try await apply(bootstrap, changes: changes, generation: generation, from: client)
            } status: { [weak self] phase in await self?.update(phase, from: client) }
        } catch is CancellationError { return }
        catch { handleWatchFailure(error, from: client) }
    }
    private func handleWatchFailure(_ error: Error, from client: ChecklistClient) {
        guard self.client === client else { return }
        startupPending = false
        if streamStatus != .revoked, streamStatus != .authenticationRequired { update(.stale, from: client) }
        retryOrigin = (error as? ClientError) == .trust ? client.origin : nil
        describe(error)
    }
    package func stopWatching() async { watchTask?.cancel(); await watchTask?.value; watchTask = nil }
    package func apply(
        _ bootstrap: WorkspaceBootstrap?, changes: [ResourceInvalidation],
        generation: ReconciliationGeneration, from client: ChecklistClient
    ) async throws {
        guard self.client === client else { throw CancellationError() }
        let refreshInbox = try inbox?.beginReconciliation(bootstrap: bootstrap != nil, changes: changes, generation: generation) == true
        if bootstrap != nil || changes.contains(where: ProjectionInvalidationRules.changesOrchestrator) {
            try await loadDesignation(client, generation: generation)
        }
        try Task.checkCancellation(); guard self.client === client else { throw CancellationError() }
        try await watcher?.reconcile(bootstrap, changes: changes, generation: generation, client: client)
        if refreshInbox { try await inbox?.read(using: client, generation: generation) }
        if bootstrap != nil || !changes.isEmpty {
            let scope = changes.contains(where: { $0.delivery != nil }) ? (try? await client.currentScope()) : nil
            guard self.client === client else { throw CancellationError() }
            try generation.publish {
                refreshDesktopAlerts(using: client, changes: changes, scope: scope, isBootstrap: bootstrap != nil)
                desktopEvents.publish(changes, reset: bootstrap != nil, client: client)
            }
        }
        schedulePendingReconcile(for: client, changes: changes)
    }
    private func loadDesignation(_ client: ChecklistClient, generation: ReconciliationGeneration? = nil) async throws {
        let designation = try await client.read(.init(["v1", "orchestrator"])).decode(ConnectionDesignation.self).designation
        try Task.checkCancellation(); guard self.client === client else { return }
        if let generation {
            try generation.publish { if orchestrator != designation { orchestrator = designation } }
        } else if orchestrator != designation {
            orchestrator = designation
        }
    }
    private func update(_ phase: StreamStatus, from client: ChecklistClient) {
        guard self.client === client else { return }
        if streamStatus != phase { streamStatus = phase }
        forwardStatusToWatcher(phase)
        applyPhaseEffects(phase, client: client)
        let nextStatus = Self.statusText(for: phase)
        if status != nextStatus { status = nextStatus }
    }
    private func applyPhaseEffects(_ phase: StreamStatus, client: ChecklistClient) {
        if ![.stale, .resynchronizing, .waitingForReconciliation].contains(phase), startupPending { startupPending = false }
        if phase != .current { clearDesktopAlerts() } else { Task { await reconcilePending(client) } }
        if [.revoked, .authenticationRequired].contains(phase), orchestrator != nil { orchestrator = nil }
    }
    private static func statusText(for phase: StreamStatus) -> String {
        switch phase {
        case .resynchronizing: "Resynchronizing…"
        case .current: "Connected"
        case .stale: "Offline. Displayed information may be out of date."
        case .waitingForReconciliation:
            "Waiting for the previous update to finish before reconnecting. Displayed information may be out of date."
        case .waitingForUnlock: "Waiting for this Mac to unlock to reconnect."
        case .revoked: "This device’s access was revoked."
        case .authenticationRequired: "Checklist is reconnecting."
        }
    }
    private func forwardStatusToWatcher(_ phase: StreamStatus) { if watcher?.status != phase { watcher?.connectionStatus(phase) } }
}

extension ConnectionModel {
    private func resolveOrigin(_ target: ServerOrigin?) throws -> ServerOrigin {
        if let target { return target }
        return try ServerOrigin(originText.trimmingCharacters(in: .whitespacesAndNewlines))
    }
    package func finishProbe(_ selected: ChecklistClient, origin: ServerOrigin, initial: Bool, generation: UInt64? = nil) async throws {
        let probe = try await initial ? selected.probeAtLaunch() : selected.probe()
        try Task.checkCancellation()
        if let generation, connectGeneration != generation { return }
        preferences.set(origin.description, forKey: "serverOrigin")
        if generation != nil && !probe.bound { clearConnection() }
        show(probe)
        if probe.bound { startWatching(selected) }
    }
    package func selectClient(for origin: ServerOrigin) async -> ChecklistClient? {
        if client?.origin != origin {
            if let client { await reconcilePending(client) }
            await stopWatching(); await client?.close()
            client = ChecklistClient(origin: origin)
        }
        return client
    }
    private func refreshOrWake(_ selected: ChecklistClient) async {
        if streamStatus == .current { watcher?.refresh() } else { await selected.wakeReconnect() }
    }
    package func noteConnectFailure(_ error: Error, origin: ServerOrigin?) {
        describe(error)
        let failure = error as? ClientError
        let retryAutomatically = failure?.endsWatch != true
        guard let origin, retryAutomatically || failure == .trust else { return }
        retryOrigin = origin
        guard retryAutomatically else { return }
        retryTask = Task { [weak self, retryDelay] in
            do { try await Task.sleep(for: retryDelay) } catch { return }
            self?.handleWake()
        }
    }
}

private extension ConnectionModel {
    func describe(_ error: Error) {
        if case ClientError.identityChanged = error {
            clearDesktopAlerts(); watcher?.detach()
            (streamStatus, identity, orchestrator, bound, fingerprint, canReplace) = (nil, nil, nil, false, nil, true)
            status = "The server’s installation identity changed. Verify it with your operator."
            return
        }
        status = Self.statusDescription(for: error, bound: bound)
    }

    static func statusDescription(for error: Error, bound: Bool) -> String {
        switch error {
        case ClientError.invalidOrigin: "Enter an HTTPS origin without a path, login, query or fragment."
        case ClientError.trust: "The certificate or server name could not be verified by macOS."
        case ClientError.offline: "The server is offline or unreachable."
        case ClientError.pairingRequired: bound ? "Checklist could not renew this device’s access." : "Pairing required."
        default: authOrStorageDescription(for: error)
        }
    }

    static func authOrStorageDescription(for error: Error) -> String {
        switch error {
        case ClientError.invalidProof: "The pairing or authentication proof was invalid."
        case ClientError.signingUnavailable: "Checklist could not use this Mac’s Secure Enclave key."
        case ClientError.revoked, ClientError.refused(403, _): "Access was refused or revoked."
        case ClientError.fileStore, ClientError.credentialMismatch: "Checklist could not use its private credential file."
        case ClientError.refused(let code, _): "The server refused the request (HTTP \(code))."
        default: "Checklist could not verify the server response."
        }
    }
}
