import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

@MainActor
final class MediaProjectionParityTests: XCTestCase {
    func testRoundClosureUsesAuthoritativeCountsAndExactReferences() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == Self.roundPath else { return false }
            OwnerFixture.respond(reply, data: Self.round(blocked: true))
            return true
        }
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p")
            let read = try await MediaRoundClosure.read("round", using: api)
            let readiness = try XCTUnwrap(read)
            XCTAssertEqual(readiness.counts, [.pending: 0, .stale: 0, .missingFollowUp: 23])
            XCTAssertEqual(readiness.references?.first?.item, "item")
            XCTAssertEqual(readiness.references?.first?.decision, "decision")
            XCTAssertEqual(readiness.references?.first?.target, "target")
            XCTAssertEqual(readiness.references?.first?.basis, fixtureDigest)
            XCTAssertThrowsError(try readiness.command(using: api))
            XCTAssertTrue(fixture.requests(Self.countsPath).isEmpty)
            XCTAssertTrue(fixture.requests(Self.finishPath).isEmpty)
        }
    }

    func testReadyRoundFinishesWithTheSignedManifest() async throws {
        let fixture = try Self.finishFixture(allowed: true)
        try await fixture.withSession { scope in
            let result = try await finishRound(fixture, scope: scope)
            guard case .committed(_, let data) = result else { return XCTFail("Round did not close.") }
            XCTAssertEqual(data["id"].string, "round")
            XCTAssertEqual(fixture.requests(Self.finishPath).count, 1)
            XCTAssertTrue(fixture.requests(Self.countsPath).isEmpty)
        }
    }

    func testReadyRoundPreservesServerRefusal() async throws {
        let fixture = try Self.finishFixture(allowed: false)
        try await fixture.withSession { scope in
            do {
                _ = try await finishRound(fixture, scope: scope)
                XCTFail("The closure receipt must preserve the server refusal.")
            } catch ClientError.refused(412, "TARGET_CHANGED") {}
            XCTAssertEqual(fixture.requests(Self.finishPath).count, 1)
            XCTAssertTrue(fixture.requests(Self.countsPath).isEmpty)
        }
    }

    func testRoundHeaderUnavailableOrRefusedSendsNoFinish() async throws {
        for status in [404, 501, 403] {
            let fixture = try OwnerFixture { request, reply, _ in
                guard request.path == Self.roundPath else { return false }
                reply.json(status, [:])
                return true
            }
            try await fixture.withSession { _ in
                let api = MediaClient(client: fixture.client, project: "p")
                do {
                    let result = try await MediaRoundClosure.read("round", using: api)
                    XCTAssertNil(result)
                    XCTAssertNotEqual(status, 403)
                } catch ClientError.refused(403, _) { XCTAssertEqual(status, 403) }
                XCTAssertEqual(fixture.requests(Self.roundPath).count, 1)
                XCTAssertTrue(fixture.requests(Self.countsPath).isEmpty)
                XCTAssertTrue(fixture.requests(Self.finishPath).isEmpty)
            }
        }
    }

    func testLegacyRoundHeaderFallsBackToUnfilteredCounts() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case Self.roundPath:
                var header = Self.round()
                header["closure_readiness"] = nil
                header["closure_readiness_blockers"] = nil
                OwnerFixture.respond(reply, data: header)
            case Self.countsPath:
                XCTAssertEqual(request.query, "project_id=p&round_id=round")
                OwnerFixture.respond(reply, data: ["round_id": "round", "counts": ["pending": 3]])
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p")
            let readiness = try await MediaRoundClosure.read("round", using: api)
            XCTAssertEqual(readiness?.counts[.pending], 3)
            XCTAssertNil(readiness?.references)
            XCTAssertEqual(fixture.requests(Self.countsPath).count, 1)
        }
    }

    func testReadinessChangeAfterOwnerPresencePreventsFinish() async throws {
        let presence = Record<Bool>()
        let fixture = try OwnerFixture(onPresence: { presence.add(true) }) { request, reply, _ in
            guard request.path == Self.roundPath else { return false }
            OwnerFixture.respond(reply, data: Self.round(blocked: !presence.values.isEmpty))
            return true
        }
        try await fixture.withSession { scope in
            let api = MediaClient(client: fixture.client, project: "p")
            let read = try await MediaRoundClosure.read("round", using: api)
            let action = try XCTUnwrap(read).command(using: api).action(using: api)
            fixture.device.permit()
            do {
                _ = try await action.send(using: fixture.client, scope: scope)
                XCTFail("A new blocker must stop the command.")
            } catch ClientError.stale {}
            XCTAssertTrue(fixture.requests(Self.finishPath).isEmpty)
        }
    }

    nonisolated private static let roundPath = "/v1/queries/media_round_header"
    nonisolated private static let countsPath = "/v1/queries/media_item_counts"
    nonisolated private static let finishPath = "/v1/commands/media_round_finish"

    private func finishRound(_ fixture: OwnerFixture, scope: InstallationScope) async throws -> OwnerResult {
        let api = MediaClient(client: fixture.client, project: "p")
        let read = try await MediaRoundClosure.read("round", using: api)
        let action = try XCTUnwrap(read).command(using: api).action(using: api)
        fixture.device.permit()
        return try await action.send(using: fixture.client, scope: scope)
    }

    private static func finishFixture(allowed: Bool) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            switch request.path {
            case Self.roundPath:
                XCTAssertEqual(request.query, "project_id=p&round_id=round")
                OwnerFixture.respond(reply, data: Self.round())
            case Self.finishPath:
                XCTAssertEqual(request.fields["expected_revision"] as? Int, 9)
                XCTAssertEqual(request.fields["manifest_id"] as? String, "manifest")
                XCTAssertEqual(request.fields["manifest_digest"] as? String, fixtureDigest)
                XCTAssertEqual(request.fields["observed_context_token"] as? String, "observed-context")
                OwnerFixture.accept(request, using: service, reply, data: ["id": "round"], allowed: allowed)
            default: return false
            }
            return true
        }
    }

    nonisolated private static func round(blocked: Bool = false) -> [String: Any] {
        let refs = blocked ? [["kind": "missing_follow_up", "item_id": "item", "target_id": "target",
                              "decision_id": "decision", "review_basis_signature": fixtureDigest]] : []
        return ["project_id": "p", "id": "round", "state": "open", "revision": 9,
                "manifest": ["id": "manifest", "digest": fixtureDigest], "observed_context_token": "observed-context",
                "closure_readiness": ["pending": 0, "stale": 0, "missing_follow_up": blocked ? 23 : 0],
                "closure_readiness_blockers": refs]
    }
}
