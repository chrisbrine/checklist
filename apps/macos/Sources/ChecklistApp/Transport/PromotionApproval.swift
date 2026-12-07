import CryptoKit
import Foundation

struct PromotionScope: Codable, Equatable {
    struct Source: Codable, Equatable {
        let store_id: String
        let incarnation: String
    }

    struct Target: Codable, Equatable {
        let database_name: String
        let server_id: String
        let incarnation: String
        let object_bucket: String
        let server_origin: String

        func installation() throws -> OwnerInstallation {
            let origin = try ServerOrigin(server_origin)
            guard origin.description == server_origin, server_id.isWireUUID, incarnation.isWireUUID,
                  !database_name.isEmpty, !object_bucket.isEmpty else { throw ClientError.invalidRequest }
            return OwnerInstallation(origin: origin, serverID: server_id, incarnation: incarnation, authorityEpoch: "1")
        }
    }

    let source: Source
    let target: Target

    func validate() throws {
        guard source.store_id.isWireUUID, source.incarnation.isWireUUID else { throw ClientError.invalidRequest }
        _ = try target.installation()
    }
}

struct PromotionApproval: Encodable {
    static let purpose = "owner-cutover-approval"
    private static let domain = "checklist-private-move-v1"
    let statement: Statement
    let signature: [UInt8]

    struct Destination: Codable {
        let server: String
        let incarnation: String
        let build: [UInt8]
    }

    struct Statement: Encodable {
        let verification_digest: [UInt8]
        let destination: Destination
        let owner_device: String
        let owner_generation = 1
        let expires_at = "2000-01-01T00:00:00Z"
    }

    private struct Verification: Decodable {
        let destination: Destination
        let source_incarnation: String
        let discrepancies: UInt64
        let target_graph_digest: [UInt8]
    }

    static func sign(
        _ input: Data, scope: PromotionScope, device: String, verifier: P256.Signing.PublicKey, using sign: DeviceSigner
    ) throws -> Self {
        guard input.count <= 16_384 else { throw ClientError.responseTooLarge }
        try CanonicalJSON.validate(input)
        guard let request = try JSONSerialization.jsonObject(with: input) as? [String: Any],
              Set(request.keys) == ["purpose", "verification"], request["purpose"] as? String == purpose,
              let receipt = request["verification"] as? [String: Any], Set(receipt.keys) == ["statement", "signature"],
              let proof = receipt["statement"] as? [String: Any], let wireSignature = receipt["signature"]
        else { throw ClientError.invalidRequest }
        let verification = try checkedProof(proof, scope: scope)
        let signature = try JSONDecoder().decode([UInt8].self, from: serialized(wireSignature))
        let verifierMessage = try message("independent-verification", proof)
        guard verifier.isValidSignature(try .init(rawRepresentation: signature), for: verifierMessage),
              device.isWireUUID else { throw ClientError.invalidProof }
        let receiptDigest = SHA256.hash(data: try CanonicalJSON.encode(serialized(receipt)))
        let statement = Statement(verification_digest: Array(receiptDigest), destination: verification.destination,
                                  owner_device: device)
        let body = try JSONSerialization.jsonObject(with: JSONEncoder().encode(statement))
        let raw = try sign(message(purpose, body))
        guard raw.count == 64 else { throw ClientError.invalidProof }
        return Self(statement: statement, signature: Array(raw))
    }

    private static func checkedProof(_ proof: [String: Any], scope: PromotionScope) throws -> Verification {
        let digestNames = ["source_snapshot", "source_fence_digest", "manifest_digest", "projected_digest", "target_graph_digest"]
        let names = digestNames + ["destination", "source_incarnation", "source_fence", "discrepancies"]
        guard Set(proof.keys) == Set(names), let fence = proof["source_fence"] as? String, fence.isWireUUID,
              let destination = proof["destination"] as? [String: Any],
              Set(destination.keys) == ["server", "incarnation", "build"] else { throw ClientError.invalidProof }
        for name in digestNames {
            guard let value = proof[name],
                  try JSONDecoder().decode([UInt8].self, from: serialized(value)).count == 32
            else { throw ClientError.invalidProof }
        }
        let verification = try JSONDecoder().decode(Verification.self, from: serialized(proof))
        guard verification.destination.server == scope.target.server_id,
              verification.destination.incarnation == scope.target.incarnation, verification.destination.build.count == 32,
              verification.source_incarnation == scope.source.incarnation, verification.discrepancies == 0,
              verification.target_graph_digest.contains(where: { $0 != 0 }) else { throw ClientError.invalidProof }
        return verification
    }

    private static func message(_ purpose: String, _ statement: Any) throws -> Data {
        try CanonicalJSON.encode(serialized([domain, purpose, statement]))
    }

    private static func serialized(_ value: Any) throws -> Data {
        try JSONSerialization.data(withJSONObject: value)
    }
}
