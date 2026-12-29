import Foundation

/// Coalesces concurrent `@MainActor` async loads by key with per-waiter cancellation isolation and epoch invalidation.
@MainActor
package final class CoalescedLoader<Key: Hashable & Sendable, Value: Sendable> {
    private final class Pending {
        let id = UUID()
        let epoch: UUID
        var task: Task<Void, Never>?
        var waiters: [UUID: CheckedContinuation<Value, any Error>] = [:]
        init(epoch: UUID) { self.epoch = epoch }
    }

    private var inFlight: [Key: Pending] = [:]

    package init() {}

    package func run(key: Key, epoch: UUID, work: @escaping @Sendable () async throws -> Value) async throws -> Value {
        try Task.checkCancellation()
        let waiterID = UUID()
        let pending = (inFlight[key]?.epoch == epoch ? inFlight[key] : nil) ?? start(key: key, epoch: epoch, work: work)
        let pendingID = pending.id
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                register(key: key, pendingID: pendingID, waiterID: waiterID, continuation: continuation)
            }
        } onCancel: {
            Task { @MainActor [weak self] in self?.cancel(key: key, pendingID: pendingID, waiterID: waiterID) }
        }
    }

    private func register(key: Key, pendingID: UUID, waiterID: UUID,
                          continuation: CheckedContinuation<Value, any Error>) {
        guard !Task.isCancelled, let active = inFlight[key], active.id == pendingID else {
            if let active = inFlight[key], active.id == pendingID, active.waiters.isEmpty {
                inFlight[key] = nil
                active.task?.cancel()
            }
            continuation.resume(throwing: CancellationError())
            return
        }
        active.waiters[waiterID] = continuation
    }

    private func cancel(key: Key, pendingID: UUID, waiterID: UUID) {
        guard let active = inFlight[key], active.id == pendingID,
              let waiter = active.waiters.removeValue(forKey: waiterID) else { return }
        waiter.resume(throwing: CancellationError())
        if active.waiters.isEmpty { inFlight[key] = nil; active.task?.cancel() }
    }

    private func start(key: Key, epoch: UUID, work: @escaping @Sendable () async throws -> Value) -> Pending {
        let pending = Pending(epoch: epoch)
        inFlight[key] = pending
        pending.task = Task { [weak self] in
            let outcome: Result<Value, any Error>
            do { outcome = .success(try await work()) } catch { outcome = .failure(error) }
            guard let self, self.inFlight[key] === pending else { return }
            self.inFlight[key] = nil
            let waiters = Array(pending.waiters.values)
            pending.waiters.removeAll()
            switch outcome {
            case .success(let value): waiters.forEach { $0.resume(returning: value) }
            case .failure(let error): waiters.forEach { $0.resume(throwing: error) }
            }
        }
        return pending
    }

    package func cancelAll(throwing error: any Error) {
        let cancelled = inFlight.values
        inFlight.removeAll()
        for pending in cancelled {
            pending.task?.cancel()
            pending.waiters.values.forEach { $0.resume(throwing: error) }
            pending.waiters.removeAll()
        }
    }
}
