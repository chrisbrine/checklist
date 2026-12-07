import ChecklistTransport
import Foundation
import Security

package struct MachineApprovalPermit: Sendable {
    package enum Use: String {
        case approval = "ChecklistMachineApprovalPermits"
        case revocation = "ChecklistMachineRevocationPermits"
        case associate = "ChecklistMachineHostPermits"
        case rename = "ChecklistComputerRenamePermits"
        case grants = "ChecklistMachineGrantPermits"
    }

    let id: String
    package let digest: String
    package let issuer: String
    package let epoch: String
    let fixtureCA: Data?

    package static func current(digest: String, issuer: String, epoch: String, use: Use) throws -> Self {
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
        return try find(in: plist, digest: digest, issuer: issuer, epoch: epoch, use: use)
    }

    static func find(in plist: [String: Any], digest: String, issuer: String, epoch: String, use: Use = .approval) throws -> Self {
        guard let permits = plist[use.rawValue] as? [[String: Any]],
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

    func access(at installation: OwnerInstallation) throws
        -> (client: ChecklistClient, storage: MachineApprovalStorage, lock: FileHandle) {
        try ChecklistClient.machineMaintenanceAccess(at: installation, permitID: id, fixtureCA: fixtureCA)
    }
}
