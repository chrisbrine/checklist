import Foundation
import os

public struct ReconciliationGeneration: Sendable {
    private let pending = OSAllocatedUnfairLock(initialState: true)
    fileprivate let deadline: ContinuousClock.Instant

    package init(limit: Duration) {
        deadline = ContinuousClock.now + limit
    }

    /// Commits a synchronous state update under the expiration lock. Prepare the update before calling.
    public func publish(_ update: () -> Void) throws {
        // The commit runs synchronously on the caller's executor and never crosses isolation.
        try pending.withLockUnchecked { active in
            try Task.checkCancellation()
            guard active, ContinuousClock.now < deadline else { throw ClientError.stale }
            update()
        }
    }

    package func check() throws {
        try publish {}
    }

    package func finish() -> Bool {
        pending.withLock { active in
            let wasActive = active
            active = false
            return wasActive
        }
    }
}

package struct DeadlineAttempt<Value: Sendable> {
    package let task: Task<Void, Never>
    package let value: @Sendable () async throws -> Value
}

package func startDeadline<T: Sendable>(
    _ limit: Duration, timeoutError: ClientError,
    discard: @escaping @Sendable (T) -> Void = { _ in },
    operationReturned: (@Sendable () async -> Void)? = nil,
    _ operation: @escaping @Sendable (ReconciliationGeneration) async throws -> T
) -> DeadlineAttempt<T> {
    let generation = ReconciliationGeneration(limit: limit)
    let (results, resultWriter) = AsyncStream<Result<T, Error>>.makeStream(bufferingPolicy: .bufferingOldest(1))
    let work = Task {
        let result: Result<T, Error>
        do {
            try generation.check()
            result = .success(try await operation(generation))
        } catch { result = .failure(error) }
        let won = generation.finish()
        let onTime = ContinuousClock.now < generation.deadline
        await operationReturned?()
        if won && onTime {
            if case .terminated = resultWriter.yield(result), case .success(let value) = result { discard(value) }
        } else {
            if won { resultWriter.yield(.failure(timeoutError)) }
            if case .success(let value) = result { discard(value) }
        }
    }
    let timer = Task {
        do { try await Task.sleep(until: generation.deadline, clock: .continuous) }
        catch { return }
        if generation.finish() { resultWriter.yield(.failure(timeoutError)) }
    }
    return DeadlineAttempt(task: work) {
        defer {
            _ = generation.finish()
            work.cancel()
            timer.cancel()
            resultWriter.finish()
        }
        // The first result releases the waiter even if the work ignores cancellation.
        var iterator = results.makeAsyncIterator()
        guard let result = await iterator.next() else { throw CancellationError() }
        return try result.get()
    }
}
