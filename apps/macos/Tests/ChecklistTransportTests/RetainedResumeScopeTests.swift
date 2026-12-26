@testable import ChecklistTestFixtures
import CryptoKit
import Foundation
import XCTest
@testable import ChecklistTransport

final class RetainedResumeScopeTests: XCTestCase {
    private let verifier = P256.Signing.PrivateKey()
    private let owner = P256.Signing.PrivateKey()
    private let source = "67784b45-0181-4e1b-be1c-15697dba4476"
    private let device = "45d95f25-c9a5-4076-b81f-d040856033a7"
    private let origin = "https://fixture.example:8443"
    private let digest = Array(repeating: UInt8(0xab), count: 32)
    private var digestHex: String { String(repeating: "ab", count: 32) }
    private var start: Int64 { RetainedResumeScope.gateDeadline }
    private var journal: RetainedReadbackBinding.Journal {
        .init(projected: digestHex, namespace_sha256: String(repeating: "cd", count: 32),
              verification_run: source, verifier_build: RetainedResumeScope.verifierBuild)
    }

    private var authority: RetainedResumeAuthority {
        let scope = PromotionScope(
            source: .init(store_id: source, incarnation: source),
            target: .init(database_name: "fixture", server_id: RetainedResumeScope.server,
                          incarnation: RetainedResumeScope.incarnation, object_bucket: "fixture", server_origin: origin)
        )
        return .init(scope: scope, device: device, verifier: verifier.publicKey)
    }

    private func octets(_ hex: String) -> [UInt8] {
        let bytes = hex.utf8
        return stride(from: 0, to: bytes.count, by: 2).map { offset in
            UInt8(String(decoding: bytes.dropFirst(offset).prefix(2), as: UTF8.self), radix: 16)!
        }
    }

    private func verifierStatement() throws -> [String: Any] {
        return ["destination": ["server": RetainedResumeScope.server, "incarnation": RetainedResumeScope.incarnation,
                                "build": octets(RetainedResumeScope.build)],
                "source_incarnation": source, "source_fence": source, "discrepancies": 0,
                "target_graph_digest": digest, "projected_digest": octets(try RetainedReadbackBinding.binding(journal)),
                "manifest_digest": digest,
                "source_snapshot": digest, "source_fence_digest": digest]
    }

    private func receipt(_ statement: [String: Any], signature: Any? = nil) throws -> Data {
        let signed = try verifier.signature(for: RetainedVerifierReceipt.message("independent-verification", statement))
        return try JSONSerialization.data(withJSONObject: [
            "statement": statement, "signature": signature ?? Array(signed.rawRepresentation)
        ])
    }

    private func marker(attempt: String = RetainedResumeScope.attempt,
                        profile: String = RetainedResumeScope.profile, projection: String? = nil) throws -> Data {
        try JSONSerialization.data(withJSONObject: [
            "attempt": attempt, "profile_sha256": profile, "projected_sha256": projection ?? digestHex
        ])
    }

    private func summary(_ input: RetainedReadbackBinding.Journal? = nil) throws -> Data {
        let wire = try JSONSerialization.jsonObject(with: JSONEncoder().encode(input ?? journal))
        return try JSONSerialization.data(withJSONObject: [
            "format": "checklist-move-verification-v1", "status": "verified",
            "target_graph_sha256": digestHex, "target": ["journal": wire]
        ])
    }

    private func sign(_ receipt: Data, marker: Data? = nil, summary: Data? = nil, now: Int64? = nil) throws -> Data {
        let evidence = try RetainedResumeEvidence(receipt: receipt, marker: marker ?? self.marker(),
                                                  verification: summary ?? self.summary())
        return try RetainedResumeScope.sign(evidence, authority: authority, now: now ?? start) {
            try self.owner.signature(for: $0).rawRepresentation
        }
    }

    func testSignsExactScopeAndWirePurpose() throws {
        let signedReceipt = try receipt(verifierStatement())
        let result = try RetainedVerifierReceipt.object(sign(signedReceipt), limit: 8192)
        let statement = try XCTUnwrap(result["statement"] as? [String: Any])
        XCTAssertEqual(statement["attempt"] as? String, RetainedResumeScope.attempt)
        XCTAssertEqual(statement["profile_sha256"] as? String, RetainedResumeScope.profile)
        XCTAssertEqual(statement["opening_sha256"] as? String, RetainedResumeScope.opening)
        XCTAssertEqual(statement["approved_plan_sha256"] as? String, RetainedResumeScope.plan)
        XCTAssertEqual(statement["signed_verification_sha256"] as? String, signedReceipt.sha256)
        XCTAssertEqual(statement["target_graph_sha256"] as? String, digestHex)
        XCTAssertEqual(statement["owner_device"] as? String, device)
        XCTAssertEqual(statement["owner_generation"] as? Int, 1)
        XCTAssertEqual(statement["issued_at"] as? Int64, start)
        XCTAssertEqual(statement["expires_at"] as? Int64, start + 86_400)
        let destination = try XCTUnwrap(statement["destination"] as? [String: String])
        XCTAssertEqual(destination, ["server": RetainedResumeScope.server, "incarnation": RetainedResumeScope.incarnation,
                                     "origin": origin, "build_sha256": RetainedResumeScope.build])
        let raw = try XCTUnwrap(result["signature"] as? [UInt8])
        let proof = try P256.Signing.ECDSASignature(rawRepresentation: Data(raw))
        XCTAssertTrue(owner.publicKey.isValidSignature(
            proof, for: try RetainedVerifierReceipt.message(RetainedResumeScope.purpose, statement)))
        XCTAssertFalse(owner.publicKey.isValidSignature(
            proof, for: try RetainedVerifierReceipt.message(PromotionApproval.purpose, statement)))
    }

    func testRejectsInvalidAuthorityBeforeSigning() throws {
        let wire = try receipt(verifierStatement())
        let retained = try marker()
        XCTAssertThrowsError(try RetainedResumeScope.productionSign(
            .init(receipt: wire, marker: retained, verification: summary()),
            authority: authority, ownerFingerprint: digestHex
        ) { _ in XCTFail("unapproved key reached signer"); return Data() })
    }

    func testRejectsEarlyOrOverflowingClockAndDifferentMarker() throws {
        let wire = try receipt(verifierStatement())
        for now in [start - 1, Int64.max] {
            XCTAssertThrowsError(try sign(wire, now: now))
        }
        for invalid in [try marker(attempt: "attempt-other"), try marker(profile: digestHex),
                        try marker(projection: "different")] {
            XCTAssertThrowsError(try sign(wire, marker: invalid))
        }
    }

    func testRefusesWrongProofIdentityAndMalformedSignature() throws {
        var bad = try verifierStatement()
        let target = try XCTUnwrap(bad["destination"] as? [String: Any])
        bad["destination"] = target.merging(["server": source]) { _, changed in changed }
        XCTAssertThrowsError(try sign(receipt(bad)))
        bad = try verifierStatement()
        bad["source_incarnation"] = device
        XCTAssertThrowsError(try sign(receipt(bad)))
        for badSignature in ["scalar", [true], [UInt8](repeating: 0xab, count: 64)] as [Any] {
            XCTAssertThrowsError(try sign(receipt(verifierStatement(), signature: badSignature)))
        }
    }

    func testAuthenticatesRawImportAgainstDistinctSignedBinding() throws {
        let frozenBinding = try RetainedReadbackBinding.binding(journal)
        XCTAssertEqual(frozenBinding, "f7c0fca156c52130d5c7dc241109bb6de4f5498bade12a6e6604f76b2dca10c4")
        XCTAssertNotEqual(frozenBinding, digestHex)
        let wire = try receipt(verifierStatement())
        XCTAssertNoThrow(try sign(wire))
        let differentRun = RetainedReadbackBinding.Journal(
            projected: journal.projected, namespace_sha256: journal.namespace_sha256,
            verification_run: device, verifier_build: journal.verifier_build
        )
        XCTAssertThrowsError(try sign(wire, summary: summary(differentRun)))
        var incorrectlySigned = try verifierStatement()
        incorrectlySigned["projected_digest"] = digest
        XCTAssertThrowsError(try sign(receipt(incorrectlySigned)))
    }

    func testRequiredPathCannotReadAnotherAttemptOrWriteOriginal() throws {
        let root = URL(fileURLWithPath: "/owned-fixture/Checklist Move")
        let base = root.path + "/10A-profile/"
        let input = base + "r11-fresh-control/production-scratch/" + RetainedResumeScope.attempt
            + "/signed-verification.json"
        let output = base + "r12d-resume/scope.json"
        XCTAssertTrue(OwnerKeyPreparation.handles(RetainedResumeScope.command))
        XCTAssertNoThrow(try RetainedResumeScope.checkPaths(input: input, output: output, root: root))
        XCTAssertThrowsError(try RetainedResumeScope.checkPaths(input: input, output: input, root: root))
        XCTAssertThrowsError(try RetainedResumeScope.checkPaths(input: input + ".other", output: output, root: root))
    }
}
