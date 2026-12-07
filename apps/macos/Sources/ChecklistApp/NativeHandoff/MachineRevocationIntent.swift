import ChecklistTransport
import Foundation

struct MachineRevocationIntent: Sendable {
    let installation: OwnerInstallation
    let target: MachineRevocation

    init(_ bytes: Data, permit: MachineApprovalPermit, target: String) throws {
        let envelope = try MachineApprovalIntent.envelope(bytes, digest: permit.digest, epoch: permit.epoch)
        guard envelope.body.count == 1, let issuer = envelope.body["issuer_id"] as? String,
              issuer.opaqueID == target.opaqueID, issuer.opaqueID != permit.issuer.opaqueID else {
            throw ClientError.invalidProof
        }
        self.installation = envelope.installation
        self.target = try .init(issuer: issuer)
    }
}
