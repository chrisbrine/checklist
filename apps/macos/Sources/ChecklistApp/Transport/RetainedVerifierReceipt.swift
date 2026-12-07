import CryptoKit
import Foundation

struct RetainedVerifierReceipt {
    let graphDigest: String
    let verificationBinding: String

    private struct Statement: Decodable {
        let destination: PromotionApproval.Destination
        let source_incarnation: String
        let source_fence: String
        let discrepancies: UInt64
        let target_graph_digest: [UInt8]
        let projected_digest: [UInt8]
        let manifest_digest: [UInt8]
        let source_snapshot: [UInt8]
        let source_fence_digest: [UInt8]
    }

    private static let statementFields: Set<String> = [
        "destination", "source_incarnation", "source_fence", "discrepancies", "target_graph_digest",
        "projected_digest", "manifest_digest", "source_snapshot", "source_fence_digest"
    ]

    static func read(_ wire: Data, authority: RetainedResumeAuthority) throws -> Self {
        let envelope = try object(wire, limit: 16_384)
        guard Set(envelope.keys) == ["statement", "signature"],
              let raw = envelope["statement"] as? [String: Any], Set(raw.keys) == statementFields,
              let signature = envelope["signature"] as? [Any], let destination = raw["destination"] as? [String: Any],
              Set(destination.keys) == ["server", "incarnation", "build"] else { throw ClientError.invalidProof }
        let statement = try JSONDecoder().decode(Statement.self, from: JSONSerialization.data(withJSONObject: raw))
        try check(statement, scope: authority.scope)
        let bytes = try JSONDecoder().decode([UInt8].self, from: JSONSerialization.data(withJSONObject: signature))
        let proof = try P256.Signing.ECDSASignature(rawRepresentation: Data(bytes))
        guard authority.verifier.isValidSignature(proof, for: try message("independent-verification", raw))
        else { throw ClientError.invalidProof }
        return Self(graphDigest: hex(statement.target_graph_digest),
                    verificationBinding: hex(statement.projected_digest))
    }

    private static func check(_ statement: Statement, scope: PromotionScope) throws {
        let destination = statement.destination
        let digests = [destination.build, statement.target_graph_digest, statement.projected_digest,
                       statement.manifest_digest, statement.source_fence_digest, statement.source_snapshot]
        guard digests.allSatisfy({ $0.count == 32 && $0.contains(where: { $0 != 0 }) }),
              statement.discrepancies == 0, statement.source_fence.isWireUUID,
              statement.source_incarnation == scope.source.incarnation else { throw ClientError.invalidProof }
        guard destination.server == RetainedResumeScope.server, destination.server == scope.target.server_id,
              destination.incarnation == RetainedResumeScope.incarnation,
              destination.incarnation == scope.target.incarnation,
              hex(destination.build) == RetainedResumeScope.build else { throw ClientError.invalidProof }
    }

    static func message(_ purpose: String, _ statement: Any) throws -> Data {
        let input = try JSONSerialization.data(withJSONObject: ["checklist-private-move-v1", purpose, statement])
        return try CanonicalJSON.encode(input)
    }

    static func object(_ data: Data, limit: Int) throws -> [String: Any] {
        guard data.count <= limit else { throw ClientError.responseTooLarge }
        try CanonicalJSON.validate(data)
        guard let object = try JSONSerialization.jsonObject(with: data) as? [String: Any]
        else { throw ClientError.invalidProof }
        return object
    }

    private static func hex(_ bytes: [UInt8]) -> String { bytes.map { String(format: "%02x", $0) }.joined() }
}
