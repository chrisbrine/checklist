import ChecklistTransport
import Foundation

extension MachineApprovalStorage {
    enum Attempt: Codable, Equatable {
        case reserved, issued(String), unknown(String), resolved(String, String)
    }

    func reserve() throws -> Attempt? {
        var prior: Attempt?
        try update("attempt") { previous in
            if let previous {
                prior = try JSONDecoder().decode(Attempt.self, from: previous)
                return previous
            }
            return try JSONEncoder().encode(Attempt.reserved)
        }
        return prior
    }

    func record(_ result: Attempt, replacing expected: Attempt = .reserved) throws {
        try update("attempt") { previous in
            guard let previous, try JSONDecoder().decode(Attempt.self, from: previous) == expected else {
                throw ClientError.stale
            }
            return try JSONEncoder().encode(result)
        }
    }

}

extension MachineApprovalCommand {
    struct AdministrationReply: Encodable {
        let command_id: String
        let data: WatchValue
        let outcome = "succeeded"
    }

    static func completeAdministration(
        _ pinned: PinnedMachineAdministration, prior: MachineApprovalStorage.Attempt?, client: ChecklistClient,
        storage: MachineApprovalStorage
    ) async throws -> AdministrationReply {
        let receipt = try await administrationReceipt(pinned, prior: prior, client: client)
        guard case .committed(let id, let data) = try OwnerResult(receipt) else { throw ClientError.outcomeUnknown(receipt.id) }
        try pinned.target.requireReceipt(data)
        if case .resolved? = prior { return .init(command_id: id, data: data) }
        try storage.record(.resolved(id, receipt.outcome), replacing: prior ?? .reserved)
        return .init(command_id: id, data: data)
    }

    private static func administrationReceipt(
        _ pinned: PinnedMachineAdministration, prior: MachineApprovalStorage.Attempt?, client: ChecklistClient
    ) async throws -> CommandReceipt {
        let intent = try pinned.target.intent()
        guard let prior else { return try await client.performMachineMaintenance(intent, at: pinned.installation) }
        if case .issued = prior { throw ClientError.stale }
        let id = try await originalCommand(prior, client: client)
        if case .resolved = prior {
            guard let receipt = try await client.inspectMachineApprovalCommand(id, enrollment: false, matching: intent), receipt.terminal else {
                throw ClientError.outcomeUnknown(id)
            }
            return receipt
        }
        return try await client.performMachineMaintenance(intent, at: pinned.installation, retry: id)
    }
}
