import ChecklistTransport
import Foundation
import Observation
#if canImport(ChecklistPreferences)
import ChecklistPreferences
#endif

@MainActor @Observable
final class ConnectionModel {
    let desktopEvents = DesktopEvents()
    var originText: String { didSet { if originText != oldValue { stopAutomaticRetries() } } }
    var status = "Enter a server origin to connect."
    var identity: ServiceIdentity?
    var fingerprint: String?
    var approval = ""
    var pairingCode = ""
    var verifiedServer = false
    var busy = false
    var retryingAutomatically = false
    var bound = false
    var canReplace = false
    var streamStatus: StreamStatus?
    var orchestrator: Orchestrator?
    var pendingCount = 0
    var pendingNotice: String?
    let credentialsEnabled: Bool
    var startupPending: Bool
    var settingsClient: ChecklistClient? { streamStatus == .current ? client : nil }
    var retryOnWake: Bool { retryOrigin != nil }

    @ObservationIgnored private let preferences: UserDefaults
    @ObservationIgnored var client: ChecklistClient?
    @ObservationIgnored weak var watcher: WatchModel?
    @ObservationIgnored weak var inbox: OwnerInboxModel?
    @ObservationIgnored var watchTask: Task<Void, Never>?
    @ObservationIgnored private var started = false
    @ObservationIgnored var retryOrigin: ServerOrigin?
    @ObservationIgnored var retryTask: Task<Void, Never>?
    @ObservationIgnored var automaticRetryTask: Task<Void, Never>?
    @ObservationIgnored var connectGeneration: UInt64 = 0
    @ObservationIgnored let retryDelay: Duration
    @ObservationIgnored var desktopAlerts: DesktopAlertDelivery?
    @ObservationIgnored var alertRefresh: Task<Void, Never>?
    @ObservationIgnored var reconcilingPending = false
    @ObservationIgnored var pendingReconcileAgain = false
    @ObservationIgnored private var pendingObserver: PendingNotificationToken?
    @ObservationIgnored private var wakeObserver: ConnectionWakeObserver?

    struct Orchestrator: Decodable, Equatable {
        let label: String?; let active: Bool; let sessionID: String
        private enum CodingKeys: String, CodingKey { case label, active, sessionID = "session_id" }
        var title: String { active ? label ?? sessionID : "\(label ?? sessionID) (inactive)" }
    }
    private struct Designation: Decodable { let designation: Orchestrator? }

    init(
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

    func resume() async {
        guard !started, credentialsEnabled else { return }
        started = true; startupPending = true; await connectManual(target: nil, initial: true)
    }
    func connect() async { await connectManual(target: nil, initial: false) }
    func connect(to origin: ServerOrigin) async { await connectManual(target: origin, initial: false) }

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
    func preparePairing() async {
        guard let client, !busy else { return }
        busy = true; defer { busy = false }
        do { fingerprint = try await client.pairingFingerprint(); status = "Confirm the server ID and full fingerprint with your operator." }
        catch { describe(error) }
    }
    func pair() async {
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
    func loadReplacementIdentity() async {
        guard let client, !busy else { return }
        busy = true; defer { busy = false }
        do { identity = try await client.unpairedServiceIdentity(); verifiedServer = false; status = "Verify the replacement installation with your operator before pairing again." }
        catch { describe(error) }
    }
    func acceptReplacement() async {
        guard let client, let identity, verifiedServer, !busy else { return }
        busy = true; defer { busy = false }
        do { show(try await client.acceptReplacement(confirmed: identity)); (canReplace, verifiedServer) = (false, false) }
        catch { describe(error) }
    }
    func refreshDesignation() async {
        guard let client, !busy, streamStatus == .current else { return }
        do { try await loadDesignation(client) } catch { describe(error) }
    }
    func show(_ probe: ConnectionProbe) {
        (identity, bound, status) = (probe.service, probe.bound, probe.bound ? "Connecting…" : "Pairing required.")
    }
    func clearConnection() {
        watcher?.detach(); inbox?.clear(resetScope: true)
        (identity, fingerprint, approval, pairingCode) = (nil, nil, "", "")
        (verifiedServer, bound, canReplace, streamStatus, orchestrator) = (false, false, false, nil, nil)
        (pendingCount, pendingNotice) = (0, nil)
    }
    func startWatching(_ client: ChecklistClient) {
        inbox?.clear(resetScope: true)
        watchTask = Task { [weak self] in
            defer { if self?.client === client { self?.watchTask = nil } }
            do {
                try await client.watchWithReconnect { [weak self] bootstrap, changes, generation in
                    guard let self else { throw CancellationError() }
                    try await self.apply(bootstrap, changes: changes, generation: generation, from: client)
                } status: { [weak self] phase in await self?.update(phase, from: client) }
            } catch is CancellationError { return }
            catch {
                guard self?.client === client else { return }
                self?.startupPending = false
                if self?.streamStatus != .revoked, self?.streamStatus != .authenticationRequired { self?.update(.stale, from: client) }
                self?.retryOrigin = (error as? ClientError) == .trust ? client.origin : nil
                self?.describe(error)
            }
        }
    }
    func stopWatching() async { watchTask?.cancel(); await watchTask?.value; watchTask = nil }
    func apply(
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
        let designation = try await client.read(.init(["v1", "orchestrator"])).decode(Designation.self).designation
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
    func finishProbe(_ selected: ChecklistClient, origin: ServerOrigin, initial: Bool, generation: UInt64? = nil) async throws {
        let probe = try await initial ? selected.probeAtLaunch() : selected.probe()
        try Task.checkCancellation()
        if let generation, connectGeneration != generation { return }
        preferences.set(origin.description, forKey: "serverOrigin")
        if generation != nil && !probe.bound { clearConnection() }
        show(probe)
        if probe.bound { startWatching(selected) }
    }
    func selectClient(for origin: ServerOrigin) async -> ChecklistClient? {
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
    func noteConnectFailure(_ error: Error, origin: ServerOrigin?) {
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
        switch error {
        case ClientError.invalidOrigin: status = "Enter an HTTPS origin without a path, login, query or fragment."
        case ClientError.trust: status = "The certificate or server name could not be verified by macOS."
        case ClientError.identityChanged:
            clearDesktopAlerts(); watcher?.detach()
            (streamStatus, identity, orchestrator, bound, fingerprint, canReplace) = (nil, nil, nil, false, nil, true)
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
