import ChecklistTransport
import Foundation

extension ChecklistClient {
    func approveMachine(_ intent: MachineApprovalIntent) async throws -> MachineApprovalResponse {
        let receipt = try await performMachineMaintenance(intent.approval, at: intent.installation)
        return try MachineApprovalResponse(receipt: receipt, digest: intent.digest)
    }

    func revokeMachine(_ intent: MachineRevocationIntent) async throws -> String {
        let receipt = try await performMachineMaintenance(intent.target.intent(), at: intent.installation)
        guard case .committed(let id, let data) = try OwnerResult(receipt) else {
            throw ClientError.outcomeUnknown(receipt.id)
        }
        try intent.target.requireReceipt(data)
        return id
    }

    func performMachineMaintenance(
        _ intent: OwnerIntent, at installation: OwnerInstallation, retry id: String? = nil
    ) async throws -> CommandReceipt {
        let scope = try checkMachineApprovalInstallation(installation)
        let (ready, signal) = AsyncThrowingStream<Void, Error>.makeStream(bufferingPolicy: .bufferingOldest(1))
        return try await withThrowingTaskGroup(of: Void.self) { group in
            group.addTask { await self.signalMachineApprovalReadiness(signal) }
            defer { group.cancelAll() }
            var listener = ready.makeAsyncIterator()
            guard try await listener.next() != nil else { throw ClientError.stale }
            let verify: @Sendable () async throws -> Void = {
                guard try await self.checkMachineApprovalInstallation(installation) == scope else { throw ClientError.stale }
            }
            if let id { return try await retryOwnerCommand(id, matching: intent, verifyTarget: verify) }
            return try await sendOwnerCommand(intent, verifyTarget: verify)
        }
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

package struct MachineApprovalResponse: Encodable {
    package let approval_id: String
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
