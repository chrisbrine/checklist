import Foundation

package struct ActiveTransfer: Sendable {
    let project: String
    let cancel: @Sendable () -> Void

    package init(project: String, cancel: @escaping @Sendable () -> Void) {
        self.project = project
        self.cancel = cancel
    }
}

extension Dictionary where Key == UUID, Value == ActiveTransfer {
    package mutating func cancel(project: String?) {
        for (id, transfer) in self where project?.utf8.elementsEqual(transfer.project.utf8) != false {
            transfer.cancel()
            self[id] = nil
        }
    }
}

/// One FIFO per client. Hand a released slot directly to the oldest waiter, including
/// while a revoked HTTP task winds down. A late arrival cannot overtake it.
package actor TransferQueue {
    private var active = 0
    private var waiting: [(UUID, CheckedContinuation<Void, Error>)] = []
    package var queued: Int { waiting.count }

    package init() {}

    package func run<T: Sendable>(_ work: @Sendable () async throws -> T) async throws -> T {
        try Task.checkCancellation()
        if active < 2 { active += 1 } else { try await wait(UUID()) }
        defer {
            if waiting.isEmpty { active -= 1 } else { waiting.removeFirst().1.resume() }
        }
        try Task.checkCancellation()
        return try await work()
    }

    private func wait(_ id: UUID) async throws {
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { waiting.append((id, $0)) }
        } onCancel: {
            Task { await self.cancel(id) }
        }
    }

    private func cancel(_ id: UUID) {
        guard let index = waiting.firstIndex(where: { $0.0 == id }) else { return }
        waiting.remove(at: index).1.resume(throwing: CancellationError())
    }
}
