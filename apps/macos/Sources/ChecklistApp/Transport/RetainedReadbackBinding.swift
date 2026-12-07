import Foundation

enum RetainedReadbackBinding {
    private struct ImportMarker: Decodable {
        let attempt: String
        let profile_sha256: String
        let projected_sha256: String
    }

    private struct Readback: Decodable {
        let format: String
        let status: String
        let target_graph_sha256: String
        let target: Target
    }

    private struct Target: Decodable {
        let journal: Journal
    }

    struct Journal: Codable {
        let projected: String
        let namespace_sha256: String
        let verification_run: String
        let verifier_build: String
    }

    static func check(_ evidence: RetainedResumeEvidence, verified: RetainedVerifierReceipt) throws {
        let marker = try RetainedVerifierReceipt.object(evidence.marker, limit: 8192)
        guard Set(marker.keys) == ["attempt", "profile_sha256", "projected_sha256"]
        else { throw ClientError.invalidProof }
        let retained = try JSONDecoder().decode(ImportMarker.self, from: evidence.marker)
        guard retained.attempt == RetainedResumeScope.attempt, retained.profile_sha256 == RetainedResumeScope.profile,
              evidence.verification.count <= 1024 * 1024 else { throw ClientError.invalidProof }
        try CanonicalJSON.validate(evidence.verification)
        let summary = try JSONDecoder().decode(Readback.self, from: evidence.verification)
        let journal = summary.target.journal
        guard summary.format == "checklist-move-verification-v1", summary.status == "verified",
              summary.target_graph_sha256 == verified.graphDigest, journal.projected == retained.projected_sha256,
              try binding(journal) == verified.verificationBinding else { throw ClientError.invalidProof }
    }

    static func binding(_ journal: Journal) throws -> String {
        guard journal.verification_run.isWireUUID, journal.verifier_build == RetainedResumeScope.verifierBuild
        else { throw ClientError.invalidProof }
        let fields: [Any] = ["checklist-move-verification-binding-v1", try octets(journal.projected),
                             try octets(journal.namespace_sha256), journal.verification_run,
                             try octets(journal.verifier_build)]
        return try CanonicalJSON.encode(JSONSerialization.data(withJSONObject: fields)).sha256
    }

    private static func octets(_ digest: String) throws -> [UInt8] {
        let bytes = Array(digest.utf8)
        guard bytes.count == 64, bytes.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) })
        else { throw ClientError.invalidProof }
        return try stride(from: 0, to: bytes.count, by: 2).map { offset in
            guard let byte = UInt8(String(decoding: bytes[offset...offset + 1], as: UTF8.self), radix: 16)
            else { throw ClientError.invalidProof }
            return byte
        }
    }
}
