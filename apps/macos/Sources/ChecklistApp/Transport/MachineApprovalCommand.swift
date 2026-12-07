import Darwin
import Foundation

public enum MachineApprovalCommand {
    public static func handles(_ command: String?) -> Bool { command == "--approve-machine" }

    @MainActor
    public static func run() -> Never {
        Task { @MainActor in
            do {
                try await approve(Array(CommandLine.arguments.dropFirst(2)))
                exit(0)
            } catch ClientError.outcomeUnknown(let id) {
                if id.isWireUUID { reportFailure("Machine approval outcome unknown for command \(id).") }
                exit(1)
            } catch {
                reportFailure("Machine approval refused or unavailable.")
                exit(1)
            }
        }
        dispatchMain()
    }

    private static func approve(_ arguments: [String]) async throws {
        guard Bundle.main.bundleIdentifier == "org.checklist.app", arguments.count == 3,
              arguments[0].isDigest, arguments[1].isWireUUID, arguments[2].isGeneration else {
            throw ClientError.invalidRequest
        }
        let permit = try MachineApprovalPermit.current(digest: arguments[0], issuer: arguments[1], epoch: arguments[2])
        let channel = try MachineApprovalChannel(descriptor: STDIN_FILENO)
        let intent = try MachineApprovalIntent(channel.readFrame(), digest: permit.digest, epoch: permit.epoch)
        let backing = PrivateFileStore.application(bundleID: "org.checklist.app")
        let lock = try backing.lockExistingRoot()
        defer { try? lock.close() }
        let storage = MachineApprovalStorage(underlying: backing, permitID: permit.id)
        let client = try permit.client(for: intent, storage: storage)
        do {
            try await execute(intent, permit: permit, client: client, storage: storage, channel: channel)
        } catch {
            await client.close()
            throw error
        }
        await client.close()
    }

    private static func execute(
        _ intent: MachineApprovalIntent, permit: MachineApprovalPermit, client: ChecklistClient,
        storage: MachineApprovalStorage, channel: MachineApprovalChannel
    ) async throws {
        let prior = try storage.reserve()
        if case .issued(let id)? = prior {
            reportIssued(id)
            throw ClientError.stale
        }
        if case .resolved? = prior { throw ClientError.stale }
        try await client.finishImportedOwner(installation: intent.installation, issuer: permit.issuer)
        if let prior { try await recover(prior, client: client, storage: storage) }
        let response: MachineApprovalResponse
        do {
            response = try await client.approveMachine(intent)
        } catch ClientError.outcomeUnknown(let id) {
            if id.isWireUUID { try? storage.record(.unknown(id)) }
            throw ClientError.outcomeUnknown(id)
        }
        try storage.record(.issued(response.approval_id))
        do { try channel.sendFrame(response) }
        catch { reportIssued(response.approval_id); throw error }
    }

    private static func recover(
        _ attempt: MachineApprovalStorage.Attempt, client: ChecklistClient, storage: MachineApprovalStorage
    ) async throws -> Never {
        let pending = try await client.pendingCommandIDs()
        guard pending.count == 1, let id = pending.first, id.isWireUUID else { throw ClientError.stale }
        if case .unknown(let recorded) = attempt, recorded != id { throw ClientError.stale }
        if let receipt = try await client.inspectMachineApprovalCommand(id), receipt.terminal {
            try storage.record(.resolved(id, receipt.outcome), replacing: attempt)
            reportFailure("Machine approval command \(id) resolved as \(receipt.outcome). A new permit is required.")
            throw ClientError.stale
        }
        throw ClientError.outcomeUnknown(id)
    }

    private static func reportIssued(_ id: String) {
        if id.isWireUUID { reportFailure("Machine approval \(id) was already issued. Its one-use code cannot be returned again.") }
    }

    private static func reportFailure(_ message: String) {
        FileHandle.standardError.write(Data((message + "\n").utf8))
    }
}

extension ChecklistClient {
    func inspectMachineApprovalCommand(_ id: String) async throws -> CommandReceipt? {
        guard id.isWireUUID else { throw ClientError.invalidRequest }
        try await verifyCurrentAuthority()
        let stamp = authorityStamp
        let reply = try await http.exchange(http.request("GET", ["v1", "commands", id], token: token()))
        try checkStamp(stamp)
        if reply.isAuthoritativeCommandAbsence { return nil }
        return try CommandReceipt(reply: reply, id: id, enrollment: true)
    }

    func approveMachine(_ intent: MachineApprovalIntent) async throws -> MachineApprovalResponse {
        let scope = try checkMachineApprovalInstallation(intent.installation)
        let (ready, signal) = AsyncThrowingStream<Void, Error>.makeStream(bufferingPolicy: .bufferingOldest(1))
        return try await withThrowingTaskGroup(of: Void.self) { group in
            group.addTask { await self.signalMachineApprovalReadiness(signal) }
            defer { group.cancelAll() }
            var listener = ready.makeAsyncIterator()
            guard try await listener.next() != nil else { throw ClientError.stale }
            let receipt = try await sendOwnerCommand(intent.approval) {
                guard try await self.checkMachineApprovalInstallation(intent.installation) == scope else {
                    throw ClientError.stale
                }
            }
            return try MachineApprovalResponse(receipt: receipt, digest: intent.digest)
        }
    }

    private func checkMachineApprovalInstallation(_ installation: OwnerInstallation) throws -> InstallationScope {
        let scope = try currentScope()
        guard installation.matches(scope) else { throw ClientError.identityChanged }
        return scope
    }

    private func signalMachineApprovalReadiness(_ signal: AsyncThrowingStream<Void, Error>.Continuation) async {
        do {
            try await watch(silenceLimit: .seconds(10), reconciliationLimit: .seconds(15), apply: { _, _, _ in }) { phase in
                if phase == .current {
                    signal.yield(())
                    signal.finish()
                }
                if phase == .stale { signal.finish(throwing: ClientError.offline) }
            }
            signal.finish()
        } catch { signal.finish(throwing: error) }
    }
}

struct MachineApprovalResponse: Encodable {
    let approval_id: String
    let code: String
    let intent_sha256: String

    init(receipt: CommandReceipt, digest: String) throws {
        guard receipt.outcome == "succeeded", let handoff = receipt.pairingHandoff else {
            throw ClientError.invalidResponse
        }
        approval_id = handoff.approvalID
        code = handoff.code
        intent_sha256 = digest
    }
}
