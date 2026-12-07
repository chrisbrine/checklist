import ChecklistTransport
import Darwin
import Foundation

package enum MachineApprovalCommand {
    private static let recordComputerID = "--record-local-computer-id"

    package static func handles(_ command: String?) -> Bool {
        command == recordComputerID || command.map(Invocation.commands.contains) == true
    }

    @MainActor
    package static func run() -> Never {
        Task { @MainActor in
            do {
                try await perform(Array(CommandLine.arguments.dropFirst()))
                exit(0)
            } catch ClientError.outcomeUnknown(let id) {
                if id.isWireUUID { report("Owner command outcome unknown for \(id).") }
                exit(1)
            } catch ClientError.refused(_, let code) {
                let disclosed = ["INVALID_INPUT", "FORBIDDEN", "CONFLICT", "NOT_FOUND", "OWNER_PROOF_REFUSED", "IDEMPOTENCY_CONFLICT"]
                if let code, disclosed.contains(code) { report("Owner machine command refused (\(code)).") }
                else { report("Owner machine command refused.") }
                exit(1)
            } catch {
                report("Owner machine command refused or unavailable.")
                exit(1)
            }
        }
        dispatchMain()
    }

    private static func perform(_ arguments: [String]) async throws {
        guard Bundle.main.bundleIdentifier == "org.checklist.app" else { throw ClientError.invalidProof }
        if arguments == [recordComputerID] {
            guard getuid() != 0, geteuid() == getuid() else { throw ClientError.invalidProof }
            print(try PrivateFileStore.localComputerID())
            return
        }
        let invocation = try Invocation(arguments)
        let permit = try MachineApprovalPermit.current(digest: invocation.digest, issuer: invocation.owner,
                                                       epoch: invocation.epoch, use: invocation.use)
        let channel = try invocation.pairsMac ? nil : MachineApprovalChannel(descriptor: STDIN_FILENO)
        let bytes = try channel?.readFrame() ?? MachineApprovalChannel.readMacPairingIntent()
        let intent = try invocation.intent(bytes, permit: permit)
        let access = try permit.access(at: intent.installation)
        defer { try? access.lock.close() }
        do {
            try await execute(intent, permit: permit, client: access.client, storage: access.storage, channel: channel)
        } catch {
            await access.client.close()
            throw error
        }
        await access.client.close()
    }

    private static func execute(
        _ intent: Intent, permit: MachineApprovalPermit, client: ChecklistClient,
        storage: MachineApprovalStorage, channel: MachineApprovalChannel?
    ) async throws {
        let prior = try storage.reserve()
        if case .administration(let target) = intent {
            guard let channel else { throw ClientError.invalidRequest }
            try await client.finishImportedOwner(installation: target.installation, issuer: permit.issuer)
            let reply = try await completeAdministration(target, prior: prior, client: client, storage: storage)
            try channel.sendFrame(reply)
            return
        }
        try rejectRepeatedResult(prior)
        try await client.finishImportedOwner(installation: intent.installation, issuer: permit.issuer)
        if let prior { try await reconcilePrior(prior, client: client, storage: storage, enrollment: intent.isEnrollment) }
        do { try await performLegacy(intent, client: client, storage: storage, channel: channel) }
        catch ClientError.outcomeUnknown(let id) {
            if id.isWireUUID { try? storage.record(.unknown(id)) }
            throw ClientError.outcomeUnknown(id)
        }
    }

    private static func performLegacy(
        _ intent: Intent, client: ChecklistClient, storage: MachineApprovalStorage, channel: MachineApprovalChannel?
    ) async throws {
        switch intent {
        case .approval(let approval):
            let receipt = try await client.approveMachine(approval)
            if let channel {
                try storage.record(.issued(receipt.approval_id))
                do { try channel.sendFrame(receipt) }
                catch { reportIssued(receipt.approval_id); throw error }
            } else {
                try completeMacApproval(receipt, storage: storage) { id, code in
                    try MachineApprovalChannel.openMacPairing().pair(approvalID: id, code: code)
                }
            }
        case .revocation(let revocation):
            guard let channel else { throw ClientError.invalidRequest }
            let id = try await client.revokeMachine(revocation)
            try storage.record(.resolved(id, "succeeded"))
            try channel.sendFrame(RevocationReply(command_id: id, issuer_id: revocation.target.issuer))
        case .administration: throw ClientError.invalidRequest
        }
    }

    static func completeMacApproval(
        _ receipt: MachineApprovalResponse, storage: MachineApprovalStorage, pair: (String, String) throws -> Void
    ) throws {
        try storage.record(.issued(receipt.approval_id))
        do { try pair(receipt.approval_id, receipt.code) }
        catch { reportIssued(receipt.approval_id); throw error }
    }

    private static func rejectRepeatedResult(_ prior: MachineApprovalStorage.Attempt?) throws {
        switch prior {
        case .issued(let id):
            reportIssued(id)
            throw ClientError.stale
        case .resolved(let id, _):
            if id.isWireUUID { report("Owner command \(id) already resolved.") }
            throw ClientError.stale
        default: break
        }
    }

    private static func reconcilePrior(
        _ attempt: MachineApprovalStorage.Attempt, client: ChecklistClient,
        storage: MachineApprovalStorage, enrollment: Bool
    ) async throws -> Never {
        let id = try await originalCommand(attempt, client: client)
        if let receipt = try await client.inspectMachineApprovalCommand(id, enrollment: enrollment), receipt.terminal {
            try storage.record(.resolved(id, receipt.outcome), replacing: attempt)
            report("Owner command \(id) resolved as \(receipt.outcome).")
            throw ClientError.stale
        }
        throw ClientError.outcomeUnknown(id)
    }

    static func originalCommand(_ attempt: MachineApprovalStorage.Attempt, client: ChecklistClient) async throws -> String {
        let pending = try await client.pendingCommandIDs()
        guard pending.count == 1, let id = pending.first, id.isWireUUID else { throw ClientError.stale }
        if case .unknown(let recorded) = attempt, recorded != id { throw ClientError.stale }
        if case .resolved(let recorded, _) = attempt, recorded != id { throw ClientError.stale }
        return id
    }

    private static func report(_ message: String) {
        FileHandle.standardError.write(Data((message + "\n").utf8))
    }

    private static func reportIssued(_ id: String) {
        if id.isWireUUID { report("Machine approval \(id) was already issued. Its one-use code cannot be returned again.") }
    }

    private struct RevocationReply: Encodable {
        let command_id: String
        let issuer_id: String
        let outcome = "succeeded"
    }
}
