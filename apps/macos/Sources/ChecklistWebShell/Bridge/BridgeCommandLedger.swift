import Foundation

/// One native command's identity and its translated receipt.
struct BridgeCommit: Sendable, Equatable {
    let nativeID: String
    let reply: BridgeReply
}

/// Exactly-once page commands across lost bridge replies, receipt eviction and ambiguous native failures.
///
/// Each page command UUID binds, for the bridge's lifetime, to its exact command and its native command ID. A
/// retry with the same UUID joins the running command, returns the recorded receipt, or recovers the receipt
/// from the native command ID once the bounded receipt cache has dropped it; it never submits a second native
/// command. An ambiguous failure keeps the binding, so the next retry reconciles the same native command. Only
/// a definite refusal of a command that never had an unresolved attempt forgets the UUID. A retry that changes
/// the method, project or arguments is a conflict in every state.
actor BridgeCommandLedger {
    /// Submit one command; the native ID is the one an earlier ambiguous attempt left, if any.
    typealias Submit = @Sendable (BridgeWrite, String?) async throws -> BridgeCommit
    /// Read the receipt of a committed native command again.
    typealias Recover = @Sendable (String, BridgeWrite) async throws -> BridgeReply

    private struct Fingerprint: Equatable {
        let method: BridgeWriteMethod
        /// Byte-exact UTF-8 comparison: Checklist treats canonically equivalent Unicode IDs as distinct.
        let projectID: Data
        let arguments: Data

        init(_ command: BridgeWrite) {
            method = command.method
            projectID = Data(command.projectID.utf8)
            arguments = command.arguments
        }
    }

    private enum State: Equatable {
        case running(Task<BridgeCommit, Error>)
        case unresolved(nativeID: String?)
        case completed(nativeID: String)
    }

    private struct Binding {
        let fingerprint: Fingerprint
        var state: State
    }

    private let capacity: Int
    private var bindings: [String: Binding] = [:]
    private var receipts: [String: BridgeReply] = [:]
    private var receiptOrder: [String] = []

    /// `capacity` bounds the cached receipt bodies; the oldest is dropped first and recovered on demand.
    init(capacity: Int = 128) {
        self.capacity = max(1, capacity)
    }

    func run(_ command: BridgeWrite, submit: @escaping Submit, recover: @escaping Recover) async throws -> BridgeReply {
        let id = command.commandID
        guard let binding = bindings[id] else {
            bindings[id] = Binding(fingerprint: Fingerprint(command), state: .unresolved(nativeID: nil))
            return try await attempt(id, previous: nil) { try await submit(command, nil) }
        }
        guard binding.fingerprint == Fingerprint(command) else {
            throw BridgeHTTPFailure(status: 409, code: "IDEMPOTENCY_CONFLICT")
        }
        switch binding.state {
        case .running(let task):
            return try await task.value.reply
        case .completed(let nativeID):
            if let reply = receipts[id] { return reply }
            return try await recovery(id, nativeID) { try await recover(nativeID, command) }
        case .unresolved(let nativeID):
            return try await attempt(id, previous: .unresolved(nativeID: nativeID)) { try await submit(command, nativeID) }
        }
    }

    /// Cached receipt bodies; bindings outlive them.
    var recorded: Int { receipts.count }

    private func attempt(
        _ id: String, previous: State?, _ work: @escaping @Sendable () async throws -> BridgeCommit
    ) async throws -> BridgeReply {
        let task = Task { try await work() }
        bindings[id]?.state = .running(task)
        do {
            let commit = try await task.value
            record(id, commit)
            return commit.reply
        } catch let refusal as BridgeHTTPFailure {
            if refusal.terminal, let nativeID = refusal.nativeID {
                bindings[id]?.state = .completed(nativeID: nativeID)
            } else {
                let known = refusal.nativeID ?? Self.nativeID(previous)
                if previous == nil, known == nil { bindings[id] = nil }
                else { bindings[id]?.state = .unresolved(nativeID: known) }
            }
            throw refusal
        } catch {
            let known = (error as? BridgeUnavailable)?.nativeID
            bindings[id]?.state = .unresolved(nativeID: known ?? Self.nativeID(previous))
            throw error
        }
    }

    /// Recover an evicted receipt once; a failed recovery keeps the completed binding and never resubmits.
    private func recovery(
        _ id: String, _ nativeID: String, _ work: @escaping @Sendable () async throws -> BridgeReply
    ) async throws -> BridgeReply {
        let task = Task { BridgeCommit(nativeID: nativeID, reply: try await work()) }
        bindings[id]?.state = .running(task)
        defer { if case .running? = bindings[id]?.state { bindings[id]?.state = .completed(nativeID: nativeID) } }
        let commit = try await task.value
        record(id, commit)
        return commit.reply
    }

    private func record(_ id: String, _ commit: BridgeCommit) {
        bindings[id]?.state = .completed(nativeID: commit.nativeID)
        if receipts.updateValue(commit.reply, forKey: id) == nil { receiptOrder.append(id) }
        while receiptOrder.count > capacity { receipts[receiptOrder.removeFirst()] = nil }
    }

    private static func nativeID(_ state: State?) -> String? {
        if case .unresolved(let nativeID)? = state { return nativeID }
        return nil
    }
}
