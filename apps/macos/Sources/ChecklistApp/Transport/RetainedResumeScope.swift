import CryptoKit
import Foundation

struct RetainedResumeAuthority {
    let scope: PromotionScope
    let device: String
    let verifier: P256.Signing.PublicKey
}

struct RetainedResumeEvidence {
    let receipt: Data
    let marker: Data
    let verification: Data
}

enum RetainedResumeScope {
    static let command = "--sign-retained-resume-scope"
    static let purpose = "owner-retained-resume-scope"
    static let attempt = "attempt-fcc01e84-3ddd-4349-ae39-9d41e0b4362e"
    static let profile = "48e690eddb65652edf53fcd0f5d853c48353f83944fc1c3826d69af236fa7f86"
    static let opening = "4485fd24f3d58e0f3f5bd1b6ff870961d96460f1a23ed35efa9ba894f234fd54"
    static let plan = "87bde432f5b57dcd367e81a739c3630989892e7411fc540eacc519a2550011ae"
    static let gateDeadline: Int64 = 1_796_547_300
    static let lifetime: Int64 = 86_400
    static let server = "95a2f0e4-b066-4e8c-a153-39c9e458b62e"
    static let incarnation = "9df52d8c-cc00-4a22-86aa-9a552d382e70"
    static let build = "34a0732fba9aae86ba39e1587968c28b2aa0f6674016e4df6b205d72ad137f97"
    static let verifierBuild = "5aa8928558e2beabfc7e77b05bbddeec3ddf32aa789a3a9c5d312b0b716350a5"
    private static let origin = "https://checklist.nalgrove.home.arpa:8443"
    private static let lastIssue = 9_007_199_254_740_991 - lifetime
    private static let verifierPin = "356b96a4e8f71ec336fdf3cfbc195793e828419c1fa2e645f80b85bc73751810"
    private static let ownerPin = "3a55f236413c6705e0fdff1a21d0566d11fa33d97e9d2ceb4eabc3510e10f3d0"

    struct Destination: Encodable {
        let server: String
        let incarnation: String
        let origin: String
        let build_sha256: String
    }

    private enum StatementKey: String, CodingKey {
        case attempt, profile_sha256, opening_sha256, approved_plan_sha256, owner_generation, destination
        case signed_verification_sha256, target_graph_sha256, owner_device, issued_at, expires_at
    }

    struct Statement: Encodable {
        let attempt = RetainedResumeScope.attempt
        let profile_sha256 = RetainedResumeScope.profile
        let opening_sha256 = RetainedResumeScope.opening
        let approved_plan_sha256 = RetainedResumeScope.plan
        let owner_generation = 1
        let destination: Destination
        let signed_verification_sha256: String
        let target_graph_sha256: String
        let owner_device: String
        let issued_at: Int64
        var expires_at: Int64 { issued_at + RetainedResumeScope.lifetime }

        func encode(to encoder: Encoder) throws {
            var result = encoder.container(keyedBy: StatementKey.self)
            try result.encode(attempt, forKey: .attempt)
            try result.encode(profile_sha256, forKey: .profile_sha256)
            try result.encode(opening_sha256, forKey: .opening_sha256)
            try result.encode(approved_plan_sha256, forKey: .approved_plan_sha256)
            try result.encode(owner_generation, forKey: .owner_generation)
            try result.encode(destination, forKey: .destination)
            try result.encode(signed_verification_sha256, forKey: .signed_verification_sha256)
            try result.encode(target_graph_sha256, forKey: .target_graph_sha256)
            try result.encode(owner_device, forKey: .owner_device)
            try result.encode(issued_at, forKey: .issued_at)
            try result.encode(expires_at, forKey: .expires_at)
        }
    }

    struct Envelope: Encodable {
        let statement: Statement
        let signature: [UInt8]
    }

    static func checkPaths(input: String, output: String, root: URL) throws {
        let base = root.appending(path: "10A-profile")
        let receipt = base.appending(path: "r11-fresh-control/production-scratch")
            .appending(path: attempt).appending(path: "signed-verification.json")
        let response = base.appending(path: "r12d-resume/scope.json")
        guard input == receipt.path, output == response.path else { throw ClientError.invalidRequest }
    }

    static func productionSign(
        _ evidence: RetainedResumeEvidence, authority: RetainedResumeAuthority,
        ownerFingerprint: String, using signer: DeviceSigner
    ) throws -> Data {
        guard ownerFingerprint == ownerPin, authority.verifier.x963Representation.sha256 == verifierPin,
              authority.scope.target.server_origin == origin
        else { throw ClientError.invalidProof }
        return try sign(evidence, authority: authority, now: Int64(Date().timeIntervalSince1970), using: signer)
    }

    static func sign(
        _ evidence: RetainedResumeEvidence, authority: RetainedResumeAuthority, now: Int64, using signer: DeviceSigner
    ) throws -> Data {
        guard (gateDeadline...lastIssue).contains(now), authority.device.isWireUUID
        else { throw ClientError.invalidProof }
        let verified = try RetainedVerifierReceipt.read(evidence.receipt, authority: authority)
        try RetainedReadbackBinding.check(evidence, verified: verified)
        let destination = Destination(server: server, incarnation: incarnation,
                                      origin: authority.scope.target.server_origin, build_sha256: build)
        let scope = Statement(destination: destination, signed_verification_sha256: evidence.receipt.sha256,
                              target_graph_sha256: verified.graphDigest, owner_device: authority.device,
                              issued_at: now)
        let encodedStatement = try JSONEncoder().encode(scope)
        let object = try JSONSerialization.jsonObject(with: encodedStatement)
        let signature = try signer(RetainedVerifierReceipt.message(purpose, object))
        guard signature.count == 64 else { throw ClientError.invalidProof }
        return try JSONEncoder().encode(Envelope(statement: scope, signature: Array(signature)))
    }
}
