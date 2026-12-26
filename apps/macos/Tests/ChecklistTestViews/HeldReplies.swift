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
