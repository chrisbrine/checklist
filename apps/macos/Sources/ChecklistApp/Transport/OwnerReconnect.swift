import Foundation

extension ChecklistClient {
    package func probeAtLaunch() async throws -> ConnectionProbe {
        for delay in [Duration.milliseconds(300), .seconds(1), .seconds(3), .seconds(8), .seconds(12)] {
            do { return try await probe() }
            catch let error as ClientError where error.isTransientConnectionFailure { try await Task.sleep(for: delay) }
        }
        return try await probe()
    }
    public func wakeReconnect() {
        guard !closed else { return }
        reconnectEpoch &+= 1; resumeReconnectWaiters(); nextProactiveRefresh = nil; scheduleProactiveRefreshIfNeeded()
    }
    public func watchWithReconnect(apply: @escaping Apply, status: @escaping @Sendable (StreamStatus) async -> Void) async throws {
        var nextRecovery: ContinuousClock.Instant?
        while true {
            do {
                try await watch(apply: { bootstrap, changes, generation in
                    try await apply(bootstrap, bootstrap == nil && changes.isEmpty ? [.workspaceRevalidation] : changes, generation)
                }, status: status)
                return
            } catch let error as ClientError where error == .pairingRequired || error == .stale {
                // An expired or refused access token can fence the watch during a manual read.
                try ensureOpen()
                if error == .stale, access != nil { continue }
                try await recoverOwnerAccess(earliest: nextRecovery, status: status)
                nextRecovery = .now + .seconds(30)
            }
        }
    }
    public func restoreOwnerAccess() async throws {
        guard binding != nil else { throw ClientError.pairingRequired }
        if binding?.refresh != nil || refreshTask != nil {
            do { try await refresh(); return }
            catch ClientError.pairingRequired {}
            catch let error as ClientError where error.isTransientConnectionFailure && binding?.refresh == nil {}
        }
        try await reauthenticate()
    }
    private func checkSigningForRecovery() throws {
        if let service, binding != nil { try device.checkSigning(in: installation(service)) }
    }
    private func waitForEarliestRecovery(_ earliest: ContinuousClock.Instant?, status: @Sendable (StreamStatus) async -> Void) async throws {
        guard let earliest, earliest > .now else { return }
        do { try checkSigningForRecovery() } catch ClientError.signingLocked { await status(.waitingForUnlock) }
        try await sleepOrWake(until: earliest, since: reconnectEpoch)
    }
    private func attemptOwnerRecovery() async throws {
        try checkSigningForRecovery(); _ = try await probe(); try await restoreOwnerAccess()
    }
    private func recoverOwnerAccess(earliest: ContinuousClock.Instant?, status: @escaping @Sendable (StreamStatus) async -> Void) async throws {
        try await waitForEarliestRecovery(earliest, status: status)
        var delay: Duration = .seconds(1)
        while true {
            try ensureOpen(); let epoch = reconnectEpoch
            do { try await attemptOwnerRecovery(); return }
            catch ClientError.signingLocked {
                await status(.waitingForUnlock); delay = try await waitForRecovery(delay, since: epoch)
            } catch let error where !(error is CancellationError) && (error as? ClientError)?.endsWatch != true {
                try ensureOpen(); await status(.stale); delay = try await waitForRecovery(delay, since: epoch)
            } catch ClientError.revoked { await status(.revoked); throw ClientError.revoked }
            catch ClientError.pairingRequired { await status(.authenticationRequired); throw ClientError.pairingRequired }
        }
    }
    private func waitForRecovery(_ delay: Duration, since epoch: UInt64) async throws -> Duration {
        try await sleepOrWake(until: .now + delay, since: epoch)
        return reconnectEpoch == epoch ? min(.seconds(30), delay * 2) : .seconds(1)
    }
    func sleepOrWake(until deadline: ContinuousClock.Instant, since epoch: UInt64) async throws {
        try ensureOpen(); if reconnectEpoch != epoch || deadline <= .now { return }
        let id = UUID()
        let timer = Task { [weak self] in try? await Task.sleep(until: deadline, clock: .continuous); await self?.resumeReconnectWaiter(id) }
        defer { timer.cancel() }
        await withTaskCancellationHandler {
            await withCheckedContinuation { registerReconnectWaiter(id, since: epoch, continuation: $0) }
        } onCancel: { timer.cancel(); Task { [weak self] in await self?.resumeReconnectWaiter(id) } }
        try ensureOpen()
    }
    private func registerReconnectWaiter(_ id: UUID, since epoch: UInt64, continuation: CheckedContinuation<Void, Never>) {
        if closed || Task.isCancelled || reconnectEpoch != epoch { continuation.resume() } else { reconnectWaiters[id] = continuation }
    }
    func resumeReconnectWaiters() {
        let waiters = reconnectWaiters.values; reconnectWaiters.removeAll(); for waiter in waiters { waiter.resume() }
    }
    private func resumeReconnectWaiter(_ id: UUID) { reconnectWaiters.removeValue(forKey: id)?.resume() }
    func finishRenew(path: [String], fields: [String: String], token: String?, useRefresh: Bool) async throws -> OwnerCredentials {
        do { return try await post(path, fields: fields, token: token).privateData(OwnerCredentials.self) }
        catch ClientError.refused(401, _) { if useRefresh { fence() }; throw ClientError.pairingRequired }
        catch ClientError.refused(403, _) { savedCoverage = nil; fence(); throw ClientError.revoked }
        catch { if useRefresh { fence() }; throw error }
    }
    func scheduleProactiveRefreshIfNeeded() {
        guard !closed, !authenticating, refreshTask == nil, proactiveRefreshTask == nil,
              let accessExpiry, accessExpiry - .now < .seconds(90), nextProactiveRefresh.map({ $0 <= .now }) ?? true,
              binding?.refresh?.isOwnerToken("refresh") == true else { return }
        proactiveRefreshTask = Task { [weak self] in await self?.runProactiveRefresh() }
    }
    private func runProactiveRefresh() async {
        guard !closed, let accessExpiry, accessExpiry - .now < .seconds(90) else { proactiveRefreshTask = nil; return }
        do { try await refresh(); finishProactiveRefresh(nil) } catch { finishProactiveRefresh(error as? ClientError) }
    }
    private func finishProactiveRefresh(_ error: ClientError?) {
        proactiveRefreshTask = nil; let retry = ContinuousClock.now + .seconds(30)
        nextProactiveRefresh = error.map { $0 == .signingLocked || $0 == .signingUnavailable ? max(accessExpiry ?? retry, retry) : retry }
    }
    func restoredCoverage() -> Coverage? {
        guard let saved = savedCoverage, saved.scope == binding?.scope else { savedCoverage = nil; return nil }
        return saved.coverage
    }
    func storeCoverage(_ coverage: Coverage?, revalidate: Bool = false) {
        guard let scope = binding?.scope, var coverage else { return }
        if revalidate { coverage.needsRevalidation = true }
        savedCoverage = SavedStreamCoverage(scope: scope, coverage: coverage)
    }
    func handleStreamRefusal(_ code: Int, coverage: Coverage?, status: @Sendable (StreamStatus) async -> Void) async -> ClientError {
        noteRefusal(code, project: nil)
        if code == 403 { savedCoverage = nil } else { storeCoverage(coverage, revalidate: true) }
        await status(code == 401 ? .authenticationRequired : .revoked)
        return code == 401 ? .pairingRequired : .revoked
    }
}

extension ClientError {
    /// Only these need the owner. Recovery and first-connection retries try again after every other failure.
    package var endsWatch: Bool {
        switch self {
        case .trust, .identityChanged, .credentialMismatch, .fileStore, .revoked, .refused(403, _),
             .pairingRequired, .signingUnavailable, .invalidOrigin: true
        default: false
        }
    }
    package var isTransientConnectionFailure: Bool {
        switch self { case .offline, .refused(408, _), .refused(429, _), .refused(500...599, _): true; default: false }
    }
}
