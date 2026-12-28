import ChecklistTransport
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceMediaLifecycle

extension MediaLifecycleTests {
    func testAbsentApplyReusesReservationOnlyIfRoundStillMatches() async throws {
        try await verifyAbsence(relinked: false)
        try await verifyAbsence(relinked: true)
    }

    private func verifyAbsence(relinked: Bool) async throws {
        let service = RoundService()
        service.lookupAvailable.add(false)
        service.lose.add("media_bulk_apply")
        service.options.add(.missedApply)
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let original = makeDesk(fixture.client)
            _ = try await original.read()
            var selection = form
            selection["mode"] = "all"
            _ = try await original.draft("preview_group", values: selection)
            fixture.device.permit(2)
            _ = try await original.propose("prepare_group")
            _ = try await original.propose("resume_group")
            original.end()
            service.lookupAvailable.add(true)
            service.options.add(.ambiguous)
            if relinked { service.options.add(.relinked); service.changes.add(10) }
            try await reopened(fixture) { client in
                let desk = makeDesk(client)
                let uncertain = try await desk.read()
                XCTAssertTrue(uncertain.json.contains("check_receipt"), uncertain.json)
                XCTAssertFalse(uncertain.json.contains("resume_group"))
                let retained = try await client.pendingCommandIDs()
                XCTAssertEqual(retained, [service.reserved[0]])
                service.options.add(.absence)
                try await rejectOtherChunk(client, service)
                let restored = try await desk.propose("check_receipt")
                XCTAssertTrue(restored.json.contains("resume_group"), restored.json)
                let cleared = try await client.pendingCommandIDs()
                XCTAssertTrue(cleared.isEmpty)
                XCTAssertEqual(service.posted.values, [service.reserved[0]])
                fixture.device.permit(2)
                _ = try await desk.propose("resume_group")
                let expected = relinked ? [] : service.reserved
                XCTAssertEqual(service.posted.values, [service.reserved[0]] + expected)
                let left = try await client.pendingCommandIDs()
                XCTAssertTrue(left.isEmpty)
            }
        }
    }

    private func rejectOtherChunk(_ client: ChecklistClient, _ service: RoundService) async throws {
        do {
            _ = try await client.recoverReservedMediaChunk(
                project: "p", operation: service.groupID, chunk: service.chunks[1],
                commandID: service.reserved[0], retiringAbsence: true)
            XCTFail("A different part must never retire this reservation.")
        } catch ClientError.stale {}
        let waiting = try await client.pendingCommandIDs()
        XCTAssertEqual(waiting, [service.reserved[0]])
    }

    func testTargetAndReferencesSurviveRefreshButNotChangedRowsOrEnd() async throws {
        let service = RoundService(followUp: true)
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client)
            _ = try await desk.read()
            var fields = form
            fields["query"] = "Art"
            let original = try display(await desk.draft("find_tickets", values: fields))
            let refreshed = try display(await desk.read())
            XCTAssertEqual(original["target"], refreshed["target"])
            for kind in ["items", "groups", "epics", "tickets"] {
                XCTAssertFalse(original[kind].array.isEmpty, kind)
                XCTAssertEqual(original[kind], refreshed[kind])
            }
            service.changes.add(10)
            let changed = try display(await desk.read())
            XCTAssertEqual(original["target"], changed["target"])
            XCTAssertNotEqual(original["items"], changed["items"])
            desk.end()
            let next = try display(await desk.read())
            XCTAssertNotEqual(changed["target"], next["target"])
            XCTAssertNotEqual(changed["items"], next["items"])
        }
    }
}
