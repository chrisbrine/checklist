import ChecklistTransport
import ChecklistWorkspaceAdminHost
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceMediaLifecycle

@MainActor
final class MediaLifecycleTests: XCTestCase {
    func makeDesk(_ client: ChecklistClient, place: MediaLifecyclePlace = .group_decisions) -> MediaLifecycleDesk {
        let desk = MediaLifecycleDesk(client: client, project: "p", round: "round",
                                      authorized: { true }, changed: {})
        desk.place = place
        desk.confirm = { _, _ in true }
        return desk
    }

    func display(_ snapshot: AdminSnapshot) throws -> WatchValue {
        try JSONDecoder().decode(WatchValue.self, from: Data(snapshot.json.utf8))["display"]
    }

    var form: [String: String] {
        var values = RoundForm.limits.mapValues { _ in "" }
        values["mode"] = "items"
        values["section"] = "group"
        values["decision"] = "accepted"
        return values
    }

    func testGroupFromEmptyUsesTwoReservedSignedCommands() async throws {
        let service = RoundService()
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client)
            let opened = try await desk.read()
            XCTAssertFalse(opened.json.contains("private-observation"))
            XCTAssertFalse(opened.json.contains("target-0"))
            XCTAssertFalse(opened.json.contains("item-0"))
            XCTAssertTrue(service.sends.values.isEmpty)
            let refusal = try await desk.draft("preview_group", values: form)
            XCTAssertTrue(refusal.json.contains("refused"))
            var values = form
            values["mode"] = "group"
            values["group"] = try XCTUnwrap(display(opened)["groups"].array.first?["ref"].string)
            let preview = try await desk.draft("preview_group", values: values)
            XCTAssertTrue(preview.json.contains("Sky 0"))
            XCTAssertTrue(preview.json.contains("Sky 1"))
            XCTAssertTrue(service.sends.values.isEmpty)
            fixture.device.permit(3)
            let prepared = try await desk.propose("prepare_group")
            XCTAssertTrue(prepared.json.contains("resume_group"), prepared.json)
            XCTAssertFalse(prepared.json.contains(service.reserved[0]))
            let receipt = try await desk.propose("resume_group")
            XCTAssertFalse(receipt.json.contains("resume_group"), receipt.json)
            XCTAssertTrue(receipt.json.contains("Committed"))
            _ = try await desk.propose("resume_group")
            XCTAssertEqual(service.posted.values, service.reserved)
            XCTAssertEqual(service.sends.values, ["media_bulk_prepare", "media_bulk_apply", "media_bulk_apply"])
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(pending.isEmpty)
        }
    }

    func testChangedRevisionAfterPresenceStopsClose() async throws {
        let service = RoundService()
        let fixture = try service.fixture { service.changes.add(10) }
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client, place: .close)
            _ = try await desk.read()
            fixture.device.permit()
            let refused = try await desk.propose("close_round")
            XCTAssertTrue(refused.json.contains("stale"), refused.json)
            XCTAssertTrue(service.sends.values.isEmpty)
        }
    }

    func testLostCloseReplyRecoveredAfterReopenWithoutSecondEffect() async throws {
        let service = RoundService()
        service.lose.add("media_round_finish")
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let original = makeDesk(fixture.client)
            _ = try await original.read()
            fixture.device.permit()
            let pending = try await original.propose("close_round")
            XCTAssertTrue(pending.json.contains("check_receipt"), pending.json)
            original.end()
            let client = try await fixture.reopen()
            let stream = try await fixture.startStream(client)
            let result = await Task { try await self.makeDesk(client).read() }.result
            stream.cancel()
            _ = await stream.result
            await client.close()
            let receipt = try result.get()
            XCTAssertTrue(receipt.json.contains("recorded"), receipt.json)
            XCTAssertEqual(service.sends.values, ["media_round_finish"])
        }
    }

    func testDeletionRequiresReasonAndNativeConfirmationAndReadsReceipt() async throws {
        let service = RoundService("closed")
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client, place: .delete)
            _ = try await desk.read()
            _ = try await desk.propose("delete_round")
            var values = form
            values["reason"] = "Duplicate"
            _ = try await desk.draft("edit_round", values: values)
            desk.confirm = { _, detail in
                XCTAssertTrue(detail.contains("Duplicate"))
                return false
            }
            let cancelled = try await desk.propose("delete_round")
            XCTAssertTrue(cancelled.json.contains("cancelled"))
            XCTAssertTrue(service.sends.values.isEmpty)
            desk.confirm = { _, _ in true }
            fixture.device.permit()
            let deleted = try await desk.propose("delete_round")
            XCTAssertTrue(deleted.json.contains("Round deleted"), deleted.json)
            XCTAssertEqual(fixture.requests("/v1/queries/media_round_deletion_get").count, 1)
        }
    }

    func testLostAccessDuringConfirmationAndRepeatedEndRevokeEverything() async throws {
        let service = RoundService()
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let allowed = Record<Bool>()
            let desk = MediaLifecycleDesk(client: fixture.client, project: "p", round: "round",
                                         authorized: { allowed.values.isEmpty }, changed: { XCTFail("Unexpected change") })
            _ = try await desk.read()
            desk.confirm = { _, _ in allowed.add(false); return true }
            do {
                _ = try await desk.propose("close_round")
                XCTFail("Revoked")
            } catch ClientError.revoked {}
            desk.end()
            desk.end()
            XCTAssertFalse(desk.authorized)
            XCTAssertTrue(service.sends.values.isEmpty)
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(pending.isEmpty)
        }
    }

    func testReworkPreviewAndSuccessorCarryAreBoundToDecision() async throws {
        let service = RoundService(followUp: true)
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client)
            let opened = try await desk.read()
            let shown = try display(opened)
            let item = try XCTUnwrap(shown["items"].array.first?["ref"].string)
            var fields = form
            fields["epic"] = try XCTUnwrap(shown["epics"].array.first?["ref"].string)
            fields["rework"] = item
            fields["successors"] = item
            fields["carry"] = item
            fields["title"] = "New studies"
            let prepared = try await desk.draft("preview_rework", values: fields)
            XCTAssertTrue(prepared.json.contains("Reuse ART-1"))
            XCTAssertFalse(prepared.json.contains("private-preview"))
            fixture.device.permit(2)
            _ = try await desk.propose("create_rework")
            _ = try await desk.draft("back", values: ["section": "group"])
            _ = try await desk.draft("edit_round", values: fields)
            _ = try await desk.propose("create_successor")
            let rework = try XCTUnwrap(fixture.requests("/v1/commands/media_rework_create").first)
            let successor = try XCTUnwrap(fixture.requests("/v1/commands/media_round_successor").first)
            XCTAssertEqual(rework.fields["preview_digest"] as? String, "private-preview")
            let items = try XCTUnwrap(successor.fields["items"] as? [[String: String]])
            XCTAssertEqual(items.first?["carry_decision_id"], "decision-0")
        }
    }
}
