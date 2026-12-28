import ChecklistTransport
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceMediaLifecycle

private final class SecondRound: Sendable {
    let command = UUID().uuidString.lowercased()
    let operation = UUID().uuidString.lowercased()
    let chunk = UUID().uuidString.lowercased()
    let unavailable = Record<Int>()
    let posted = Record<String>()

    func install(on first: RoundService) {
        let missing = first.groupID
        first.additionalRoute.add { [self] request, reply, service in
            if request.path == "/v1/queries/media_bulk_get", request.query?.contains(missing) == true {
                guard let status = unavailable.values.last else { return false }
                if status == 404 {
                    reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
                } else { reply.send(status) }
                return true
            }
            if request.path == "/v1/commands/media_bulk_apply" {
                guard service.verifiesCommand(request, projectIDInBody: true, commandIDInBody: true) else {
                    OwnerFixture.refuseOwnerProof(reply)
                    return true
                }
                posted.add(request.headers["checklist-command-id"] ?? "")
                reply.send(503)
                return true
            }
            if request.path == "/v1/commands/" + command {
                reply.json(OwnerFixture.receipt(command, data: ["state": "committed"]), headers: ["Cache-Control": "no-store"])
                return true
            }
            guard let data = read(request) else { return false }
            OwnerFixture.respond(reply, data: data)
            return true
        }
    }

    private func read(_ request: LoopbackHTTPS.Request) -> [String: Any]? {
        if request.path == "/v1/queries/media_bulk_get", request.query?.contains(operation) == true {
            let part: [String: Any] = ["id": chunk, "command_id": command, "state": "committed",
                                       "items": [["item_id": "tree"]], "receipt": ["state": "committed"]]
            return ["id": operation, "round_id": "healthy", "project_id": "p",
                    "action": ["disposition": "accepted"], "chunk_results": [part], "counts": ["uncommitted": 0]]
        }
        guard request.query?.contains("round_id=healthy") == true else { return nil }
        switch request.path {
        case "/v1/queries/media_round_header":
            return ["id": "healthy", "project_id": "p", "title": "Autumn forest", "revision": 1, "state": "open",
                    "observed_context_token": "current", "manifest": ["id": "trees", "digest": fixtureDigest],
                    "closure_readiness": ["pending": 1, "stale": 0, "missing_follow_up": 0], "closure_readiness_blockers": []]
        case "/v1/queries/media_item_page":
            return ["round_id": "healthy", "has_more": false, "rows": [["id": "tree", "title": "Maple", "disposition": "pending"]]]
        default: return nil
        }
    }
}

extension MediaLifecycleTests {
    private func secondDesk(_ client: ChecklistClient) -> MediaLifecycleDesk {
        MediaLifecycleDesk(client: client, project: "p", round: "healthy", authorized: { true }, changed: {})
    }

    func testDeletedOperationDoesNotDisableAnotherRoundAcrossRestart() async throws {
        let service = lostApply()
        let fixture = try service.fixture()
        let second = SecondRound()
        try await fixture.withSession { _ in
            let desk = try await preparedDesk(fixture)
            _ = try await desk.propose("resume_group")
            desk.end()
            second.install(on: service)
            second.unavailable.add(404)
            service.lookupAvailable.add(true)
            service.options.add(.ambiguous)
            try await reopened(fixture) { client in
                let healthy = secondDesk(client)
                let page = try await healthy.read()
                XCTAssertTrue(page.json.contains("Autumn forest"), page.json)
                XCTAssertTrue(page.json.contains("preview_group"), page.json)
                XCTAssertFalse(page.json.contains(service.groupID))
                let waiting = try await client.pendingCommandIDs()
                XCTAssertEqual(waiting, [service.reserved[0]])
                let edit = try await healthy.draft("edit_round", values: form)
                XCTAssertTrue(edit.json.contains("saved"), edit.json)
                service.options.add(.absence)
                let refreshed = try await healthy.read()
                XCTAssertTrue(refreshed.json.contains("preview_group"), refreshed.json)
                let cleared = try await client.pendingCommandIDs()
                XCTAssertTrue(cleared.isEmpty)
            }
            XCTAssertEqual(service.posted.values, [service.reserved[0]])
            XCTAssertTrue(second.posted.values.isEmpty)
        }
    }

    func testLegacyAppliesReconcileIndependentlyWhenFirstOperationIsUnavailable() async throws {
        let service = lostApply()
        let second = SecondRound()
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            // Simulate the featureless native journal without any management draft.
            try await loseReservation(fixture, service.groupID, service.chunks[0], service.reserved[0])
            second.install(on: service)
            try await loseReservation(fixture, second.operation, second.chunk, second.command)
            second.unavailable.add(503)
            service.lookupAvailable.add(true)
            service.options.add(.ambiguous)
            try await reopened(fixture) { client in
                let desk = secondDesk(client)
                let receipt = try await desk.read()
                XCTAssertTrue(receipt.json.contains(second.operation), receipt.json)
                XCTAssertTrue(receipt.json.contains("Committed"), receipt.json)
                second.unavailable.add(404)
                let ready = try await desk.draft("back", values: ["section": "group"])
                XCTAssertTrue(ready.json.contains("preview_group"), ready.json)
                let remaining = try await client.pendingCommandIDs()
                XCTAssertEqual(remaining, [service.reserved[0]])
                service.options.add(.confirmedFailure)
                let final = try await desk.read()
                XCTAssertFalse(final.json.contains(service.groupID))
                let cleared = try await client.pendingCommandIDs()
                XCTAssertTrue(cleared.isEmpty)
            }
            XCTAssertEqual(service.posted.values, [service.reserved[0]])
            XCTAssertEqual(second.posted.values, [second.command])
        }
    }

    private func loseReservation(_ fixture: OwnerFixture, _ operation: String, _ chunk: String, _ command: String) async throws {
        fixture.device.permit()
        do {
            _ = try await fixture.client.sendReservedMediaChunk(project: "p", operation: operation,
                                                                chunk: chunk, commandID: command) {}
            XCTFail("An unavailable reply must leave the apply pending.")
        } catch ClientError.outcomeUnknown(let id) {
            XCTAssertEqual(id, command)
        }
    }
}
