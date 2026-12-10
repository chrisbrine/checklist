import Foundation

extension ChecklistClient {
    package func probeAtLaunch() async throws -> ConnectionProbe {
        for delay in [Duration.milliseconds(300), .seconds(1), .seconds(3), .seconds(8), .seconds(12)] {
            do { return try await probe() }
            catch let error as ClientError where error.isTransientConnectionFailure {
                try await Task.sleep(for: delay)
            }
        }
        return try await probe()
    }

    public func watchWithReconnect(
        apply: @escaping Apply, status: @escaping @Sendable (StreamStatus) async -> Void
    ) async throws {
        var nextRecovery: ContinuousClock.Instant?
        while true {
            do {
                try await watch(apply: { bootstrap, changes, generation in
                    let updates = bootstrap == nil && changes.isEmpty ? [.workspaceRevalidation] : changes
                    try await apply(bootstrap, updates, generation)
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

    private func recoverOwnerAccess(
        earliest: ContinuousClock.Instant?, status: @escaping @Sendable (StreamStatus) async -> Void
    ) async throws {
        if let earliest, earliest > .now { try await Task.sleep(until: earliest, clock: .continuous) }
        var delay: Duration = .seconds(1)
        while true {
            try ensureOpen()
            do {
                _ = try await probe()
                try await restoreOwnerAccess()
                return
            } catch let error as ClientError where error.isTransientConnectionFailure {
                await status(.stale)
                try await Task.sleep(for: delay)
                delay = min(.seconds(30), delay * 2)
            } catch ClientError.revoked {
                await status(.revoked)
                throw ClientError.revoked
            } catch ClientError.pairingRequired {
                await status(.authenticationRequired)
                throw ClientError.pairingRequired
            }
        }
    }

    func finishRenew(path: [String], fields: [String: String], token: String?, useRefresh: Bool) async throws -> OwnerCredentials {
        do { return try await post(path, fields: fields, token: token).privateData(OwnerCredentials.self) }
        catch ClientError.refused(401, _) { if useRefresh { fence() }; throw ClientError.pairingRequired }
        catch ClientError.refused(403, _) { savedCoverage = nil; fence(); throw ClientError.revoked }
        catch { if useRefresh { fence() }; throw error }
    }

    func scheduleProactiveRefreshIfNeeded() {
        guard !closed, !authenticating, refreshTask == nil, proactiveRefreshTask == nil,
              let accessExpiry, accessExpiry - .now < .seconds(90),
              nextProactiveRefresh.map({ $0 <= .now }) ?? true,
              binding?.refresh?.isOwnerToken("refresh") == true else { return }
        proactiveRefreshTask = Task { [weak self] in
            guard let self else { return }
            do { try await self.refresh(); await self.finishProactiveRefresh(nil) }
            catch { await self.finishProactiveRefresh(error as? ClientError) }
        }
    }

    private func finishProactiveRefresh(_ error: ClientError?) {
        proactiveRefreshTask = nil
        nextProactiveRefresh = error.flatMap { $0 == .signingUnavailable ? accessExpiry : .now + .seconds(30) }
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
    var isTransientConnectionFailure: Bool {
        switch self {
        case .offline, .refused(408, _), .refused(429, _), .refused(500...599, _): true
        default: false
        }
    }
}
