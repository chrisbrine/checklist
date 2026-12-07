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
        if binding?.refresh != nil {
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
}

extension ClientError {
    var isTransientConnectionFailure: Bool {
        switch self {
        case .offline, .refused(408, _), .refused(429, _), .refused(500...599, _): true
        default: false
        }
    }
}
