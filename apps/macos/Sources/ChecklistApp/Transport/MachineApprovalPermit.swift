import Foundation
import Security

struct MachineApprovalPermit: Sendable {
    let id: String
    let digest: String
    let issuer: String
    let epoch: String
    let fixtureCA: Data?

    static func current(digest: String, issuer: String, epoch: String) throws -> Self {
        // This cutover command belongs to the already authorized Checklist release signer.
        let policy = #"identifier "org.checklist.app" and anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "M97PTQ2G59""#
        var requirement: SecRequirement?
        var running: SecCode?
        var staticCode: SecStaticCode?
        var information: CFDictionary?
        let flags = SecCSFlags(rawValue: 0)
        let strict = SecCSFlags(rawValue: UInt32(kSecCSStrictValidate))
        guard SecRequirementCreateWithString(policy as CFString, flags, &requirement) == errSecSuccess,
              SecCodeCopySelf(flags, &running) == errSecSuccess, let running, let requirement,
              SecCodeCheckValidity(running, flags, requirement) == errSecSuccess,
              SecCodeCopyStaticCode(running, flags, &staticCode) == errSecSuccess, let staticCode,
              SecStaticCodeCheckValidity(staticCode, strict, requirement) == errSecSuccess,
              SecCodeCopySigningInformation(staticCode, flags, &information) == errSecSuccess,
              let signing = information as? [String: Any],
              let plist = signing[kSecCodeInfoPList as String] as? [String: Any] else {
            throw ClientError.invalidProof
        }
        return try find(in: plist, digest: digest, issuer: issuer, epoch: epoch)
    }

    static func find(in plist: [String: Any], digest: String, issuer: String, epoch: String) throws -> Self {
        guard let permits = plist["ChecklistMachineApprovalPermits"] as? [[String: Any]],
              (1...2).contains(permits.count) else { throw ClientError.invalidProof }
        let entries = try permits.map(parse)
        guard Set(entries.map(\.id)).count == entries.count else { throw ClientError.invalidProof }
        let matching = entries.filter { $0.digest == digest && $0.issuer == issuer && $0.epoch == epoch }
        guard matching.count == 1, let permit = matching.first else { throw ClientError.invalidProof }
        return permit
    }

    private static func parse(_ row: [String: Any]) throws -> Self {
        let fixtureCA: Data?
        #if DEBUG
        fixtureCA = (row["fixture_ca"] as? Data).flatMap { (1...8192).contains($0.count) ? $0 : nil }
        #else
        fixtureCA = nil
        #endif
        let fields: Set<String> = ["id", "intent_sha256", "owner_issuer", "authority_epoch"]
        let allowed = fixtureCA == nil ? fields : fields.union(["fixture_ca"])
        guard allowed == Set(row.keys), let id = row["id"] as? String, id.isWireUUID,
              let digest = row["intent_sha256"] as? String, digest.isDigest,
              let issuer = row["owner_issuer"] as? String, issuer.isWireUUID,
              let epoch = row["authority_epoch"] as? String, epoch.isGeneration else { throw ClientError.invalidProof }
        return Self(id: id, digest: digest, issuer: issuer, epoch: epoch, fixtureCA: fixtureCA)
    }

    func client(for intent: MachineApprovalIntent, storage: MachineApprovalStorage) throws -> ChecklistClient {
        let origin = intent.installation.origin
        let roots: [Data]
        if let fixtureCA {
            guard URLComponents(string: origin.description)?.host == "127.0.0.1" else { throw ClientError.invalidProof }
            roots = [fixtureCA]
        } else {
            roots = []
        }
        return ChecklistClient(http: HTTPS(origin: origin, configuration: .ephemeral, testRoots: roots),
                               storage: storage, device: EnclaveDevice(storage: .init(files: storage)))
    }
}

struct MachineApprovalStorage: PrivateStorage {
    enum Attempt: Codable, Equatable {
        case reserved, issued(String), unknown(String), resolved(String, String)
    }

    let underlying: any PrivateStorage
    let permitID: String

    func read(_ account: String) throws -> Data? { try underlying.read(name(account)) }
    func update(_ account: String, _ replace: (Data?) throws -> Data?) throws {
        try underlying.update(name(account)) { previous in
            // This dedicated journal admits one command. Keep its public ID even if
            // the process dies after the response and before marking the permit issued.
            if account.hasPrefix("journal:"), let previous, try Self.containsAdmission(previous) { return previous }
            return try replace(previous)
        }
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
