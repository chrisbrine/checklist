import ChecklistTransport
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceMediaLifecycle

extension MediaLifecycleTests {
    private func reopened(_ fixture: OwnerFixture, check: @MainActor (ChecklistClient) async throws -> Void) async throws {
        let client = try await fixture.reopen()
        let stream = try await fixture.startStream(client)
        do {
            try await check(client)
        } catch {
            stream.cancel()
            _ = await stream.result
            await client.close()
            throw error
        }
        stream.cancel()
        _ = await stream.result
        await client.close()
    }

    func testMissingCloseAfterRestartNeedsAuthoritativeAbsenceAndAnotherPress() async throws {
        let service = RoundService()
        service.lose.add("media_round_finish")
        service.options.add(.ambiguous)
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let original = makeDesk(fixture.client)
            _ = try await original.read()
            fixture.device.permit()
            _ = try await original.propose("close_round")
            original.end()
            try await reopened(fixture) { client in
                let desk = makeDesk(client)
                let ambiguous = try await desk.read()
                XCTAssertTrue(ambiguous.json.contains("check_receipt"), ambiguous.json)
                XCTAssertFalse(ambiguous.json.contains("close_round"))
                let waiting = try await client.pendingCommandIDs()
                XCTAssertEqual(waiting, service.posted.values)
                service.options.add(.absence)
                let ready = try await desk.propose("check_receipt")
                XCTAssertTrue(ready.json.contains("never received"), ready.json)
                XCTAssertTrue(ready.json.contains("close_round"))
                XCTAssertFalse(ready.json.contains("check_receipt"))
                let left = try await client.pendingCommandIDs()
                XCTAssertTrue(left.isEmpty)
                XCTAssertEqual(service.sends.values, ["media_round_finish"])
            }
        }
    }

    func testConfirmedDeletionRetiresOnlyThisRoundsDraftsIncludingAfterRestart() async throws {
        try await deletion(lost: false)
        try await deletion(lost: true)
    }

    private func deletion(lost: Bool) async throws {
        let service = RoundService("closed")
        if lost { service.lose.add("media_round_delete") }
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client, place: .delete)
            _ = try await desk.read()
            let other = DraftScope(projectID: "p", form: "media-management:text:other")
            let group = DraftScope(projectID: "p", form: "media-management:group:round")
            let text = DraftScope(projectID: "p", form: "media-management:text:round")
            let client = fixture.client
            try await client.saveDraft(Data([1]), target: other)
            try await client.saveDraft(Data(service.groupID.utf8), target: group)
            var fields = form
            fields["reason"] = "Obsolete"
            _ = try await desk.draft("edit_round", values: fields)
            let saved = try await client.draft(for: text)
            XCTAssertNotNil(saved)
            fixture.device.permit()
            _ = try await desk.propose("delete_round")
            desk.end()
            try await reopened(fixture) { next in
                if lost {
                    let before = try await next.draft(for: text)
                    XCTAssertNotNil(before)
                    let result = try await self.makeDesk(next).read()
                    XCTAssertTrue(result.json.contains("Round deleted"), result.json)
                }
                let deleted = try await next.draft(for: text)
                let operation = try await next.draft(for: group)
                let kept = try await next.draft(for: other)
                XCTAssertNil(deleted)
                XCTAssertNil(operation)
                XCTAssertEqual(kept, Data([1]))
            }
            XCTAssertEqual(service.sends.values, ["media_round_delete"])
        }
    }
}
