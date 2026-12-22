import Foundation
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

@MainActor
final class MediaProjectionParityTests: XCTestCase {
    func testNativeStarterSignsTheCurrentNavigationRevision() async throws {
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case Self.navigationPath:
                XCTAssertEqual(request.query, "project_id=p")
                Self.navigation(request, reply)
            case Self.starterPath:
                XCTAssertEqual(request.fields["starter"] as? String, "animation_video")
                XCTAssertEqual(request.fields["title"] as? String, "Character previews")
                XCTAssertEqual(request.fields["expected_revision"] as? Int, 12)
                XCTAssertNil(request.fields["schema"])
                OwnerFixture.accept(request, using: service, reply, data: ["id": "created", "project_id": "p"])
            default: return false
            }
            return true
        }
        try await fixture.withSession { scope in
            let api = MediaClient(client: fixture.client, project: "p")
            let read = try await MediaStarterObservation.read(using: api)
            let target = try XCTUnwrap(read)
            XCTAssertEqual(target.etag, Self.navTag)
            let action = try target.command(.animationVideo, title: "Character previews", using: api).action(using: api)
            fixture.device.permit()
            let result = try await action.send(using: fixture.client, scope: scope)
            guard case .committed(_, let data) = result else { return XCTFail("Starter did not commit.") }
            XCTAssertEqual(data["id"].string, "created")
            XCTAssertEqual(fixture.requests(Self.starterPath).count, 1)
            XCTAssertEqual(fixture.requests(Self.navigationPath).dropFirst().last?.headers["if-none-match"], Self.navTag)
        }
    }

    func testNativeStarterReadUnavailableOrRefusedSendsNoCommand() async throws {
        for status in [404, 501, 403] {
            let fixture = try OwnerFixture { request, reply, _ in
                guard request.path == Self.navigationPath else { return false }
                reply.json(status, [:])
                return true
            }
            try await fixture.withSession { _ in
                let api = MediaClient(client: fixture.client, project: "p")
                do {
                    let result = try await MediaStarterObservation.read(using: api)
                    XCTAssertNil(result)
                    XCTAssertNotEqual(status, 403)
                } catch ClientError.refused(403, _) { XCTAssertEqual(status, 403) }
                XCTAssertEqual(fixture.requests(Self.navigationPath).count, 1)
                XCTAssertTrue(fixture.requests(Self.starterPath).isEmpty)
            }
        }
    }

    func testChangedNavigationTagAfterOwnerPresenceFencesStarter() async throws {
        let presence = Record<Bool>()
        let fixture = try OwnerFixture(onPresence: { presence.add(true) }) { request, reply, _ in
            guard request.path == Self.navigationPath else { return false }
            Self.navigation(request, reply, tag: presence.values.isEmpty ? Self.navTag : "\"12-\(String(repeating: "b", count: 64))\"")
            return true
        }
        try await fixture.withSession { scope in
            let api = MediaClient(client: fixture.client, project: "p")
            let read = try await MediaStarterObservation.read(using: api)
            let action = try XCTUnwrap(read).command(.audio, title: "", using: api).action(using: api)
            fixture.device.permit()
            do {
                _ = try await action.send(using: fixture.client, scope: scope)
                XCTFail("A changed navigation observation must stop the command.")
            } catch ClientError.stale {}
            XCTAssertTrue(fixture.requests(Self.starterPath).isEmpty)
        }
    }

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

    nonisolated private static let navigationPath = "/v1/queries/media_navigation"
    nonisolated private static let starterPath = "/v1/commands/media_type_adopt_starter"
    nonisolated private static let roundPath = "/v1/queries/media_round_header"
    nonisolated private static let countsPath = "/v1/queries/media_item_counts"
    nonisolated private static let finishPath = "/v1/commands/media_round_finish"
    nonisolated private static let navTag = "\"12-\(fixtureDigest)\""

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

    nonisolated private static func navigation(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, tag: String = navTag
    ) {
        if request.headers["if-none-match"] == tag {
            reply.send(304, headers: ["ETag": tag])
        } else {
            reply.json(["data": ["types": [], "revision": 12]], headers: ["ETag": tag])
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

extension MediaProjectionParityTests {
    func testUnavailableMediaCommandsRequireAuthoritativeAbsenceBeforeShowingEmpty() async throws {
        try await verifyMissingCommand(Self.finishPath, statusCode: 404, authoritative: true)
        try await verifyMissingCommand(Self.finishPath, statusCode: 501, authoritative: true)
        try await verifyMissingCommand(Self.starterPath, statusCode: 404, authoritative: true)
        try await verifyMissingCommand(Self.starterPath, statusCode: 501, authoritative: false)
    }

    private func verifyMissingCommand(_ path: String, statusCode: Int, authoritative: Bool) async throws {
        let command = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case Self.roundPath:
                OwnerFixture.respond(reply, data: Self.round())
            case Self.navigationPath:
                Self.navigation(request, reply)
            case path:
                XCTAssertTrue(service.verifiesCommand(request, projectIDInBody: true))
                command.add(request.headers["checklist-command-id"] ?? "")
                reply.send(statusCode)
            case "/v1/commands/\(command.values.last ?? "")":
                let headers = authoritative ? ["Cache-Control": "no-store"] : [:]
                reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: headers)
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p")
            let state = MediaCommandState()
            let intent = try await mediaCommand(path, api: api)
            fixture.device.permit()
            let data = await state.send(intent, using: api)
            XCTAssertNil(data)
            XCTAssertEqual(state.unavailable, authoritative)
            XCTAssertEqual(state.hasPending, !authoritative)
            let id = try XCTUnwrap(command.values.first)
            XCTAssertFalse(id.isEmpty)
            XCTAssertEqual(fixture.requests("/v1/commands/\(id)").count, 1)
            XCTAssertEqual(fixture.requests(path).count, 1)
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(pending, authoritative ? [] : [id])
        }
    }

    private func mediaCommand(_ path: String, api: MediaClient) async throws -> MediaCommand {
        if path == Self.finishPath {
            let readiness = try await MediaRoundClosure.read("round", using: api)
            return try XCTUnwrap(readiness).command(using: api)
        }
        let observation = try await MediaStarterObservation.read(using: api)
        return try XCTUnwrap(observation).command(.audio, title: "", using: api)
    }
}
