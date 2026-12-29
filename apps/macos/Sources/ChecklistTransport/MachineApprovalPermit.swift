import Foundation

extension ChecklistClient {
    package static func machineMaintenanceAccess(at installation: OwnerInstallation, permitID: String, fixtureCA: Data?) throws
        -> (client: ChecklistClient, storage: MachineApprovalStorage, lock: FileHandle) {
        let backing = PrivateFileStore.application(bundleID: "org.checklist.app")
        let lock = try backing.lockExistingRoot()
        let storage = MachineApprovalStorage(underlying: backing, permitID: permitID)
        let origin = installation.origin
        if fixtureCA != nil, URLComponents(string: origin.description)?.host != "127.0.0.1" {
            throw ClientError.invalidProof
        }
        let roots = fixtureCA.map { [$0] } ?? []
        let client = ChecklistClient(http: HTTPS(origin: origin, configuration: .ephemeral, testRoots: roots),
                                     storage: storage, device: EnclaveDevice(storage: .init(files: storage)))
        return (client, storage, lock)
    }
}
package struct MachineApprovalStorage: PrivateStorage {
    let underlying: any PrivateStorage
    let permitID: String

    package func read(_ account: String) throws -> Data? { try underlying.read(name(account)) }
    package func update(_ account: String, _ replace: (Data?) throws -> Data?) throws {
        try underlying.update(name(account)) { previous in
            // This dedicated journal admits one command. Keep its public ID even if
            // the process dies after the response and before marking the permit issued.
            if account.hasPrefix("journal:"), let previous, try Self.containsAdmission(previous) { return previous }
            return try replace(previous)
        }
    }

    private func name(_ account: String) -> String {
        if account == "attempt" || account.hasPrefix("journal:") { return "machine-approval:\(permitID):\(account)" }
        return account
    }

    private static func containsAdmission(_ bytes: Data) throws -> Bool {
        let journal = try JSONDecoder().decode(MachineApprovalJournal.self, from: bytes)
        return journal.containsAdmission
    }
}

private struct MachineApprovalJournal: Decodable {
    private let commands: [Entry]

    var containsAdmission: Bool { !commands.isEmpty }

    private struct Entry: Decodable {}
}
