import Foundation

/// Answers of a scripted server. The test can hold them back and let them go later.
package final class HeldReplies: @unchecked Sendable {
    private let lock = NSLock()
    private var isHolding = false
    private var held: [() -> Void] = []

    package init() {}

    /// Somebody waits for an answer now.
    package var isAsked: Bool { lock.withLock { !held.isEmpty } }
    package func hold() { lock.withLock { isHolding = true } }

    /// Keep the first action in flight while the test repeats it. Always release the server, including on failure.
    @MainActor
    package func whileHeld<Result: Sendable>(
        _ first: @escaping @MainActor () async throws -> Result,
        repeatPress: @MainActor () async throws -> Void
    ) async throws -> Result {
        hold()
        let action = Task { try await first() }
        do {
            let deadline = ContinuousClock.now + .seconds(5)
            while !isAsked {
                guard ContinuousClock.now < deadline else { throw Timeout() }
                try await Task.sleep(for: .milliseconds(10))
            }
            try await repeatPress()
        } catch {
            action.cancel()
            goOn()
            _ = await action.result
            throw error
        }
        goOn()
        return try await action.value
    }

    private struct Timeout: Error {}

    package func goOn() {
        let replies = lock.withLock { () -> [() -> Void] in
            defer { (isHolding, held) = (false, []) }
            return held
        }
        replies.forEach { $0() }
    }

    package func answer(_ send: @escaping () -> Void) {
        let isHeld = lock.withLock { () -> Bool in
            if isHolding { held.append(send) }
            return isHolding
        }
        if !isHeld { send() }
    }
}
