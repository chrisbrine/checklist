import ChecklistTransport
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceMediaLifecycle

extension MediaLifecycleTests {
    func testDroppedChunkAfterRestartReadsReceiptAndResumesOnlyRemainingPart() async throws {
        let service = RoundService()
        service.lookupAvailable.add(false)
        service.lose.add("media_bulk_apply")
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client)
            _ = try await desk.read()
            var values = form
            values["mode"] = "all"
            _ = try await desk.draft("preview_group", values: values)
            fixture.device.permit(2)
            _ = try await desk.propose("prepare_group")
            _ = try await desk.propose("resume_group")
            XCTAssertEqual(service.posted.values, [service.reserved[0]])
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(pending, [service.reserved[0]])
            desk.end()
            service.lookupAvailable.add(true)
            let client = try await fixture.reopen()
            let stream = try await fixture.startStream(client)
            let result = await Task {
                let restored = makeDesk(client)
                let receipt = try await restored.read()
                XCTAssertTrue(receipt.json.contains("resume_group"), receipt.json)
                XCTAssertEqual(service.posted.values, [service.reserved[0]])
                let unsettled = try await client.pendingCommandIDs()
                XCTAssertTrue(unsettled.isEmpty)
                fixture.device.permit()
                let done = try await restored.propose("resume_group")
                XCTAssertFalse(done.json.contains("resume_group"))
                let left = try await client.pendingCommandIDs()
                XCTAssertTrue(left.isEmpty)
                XCTAssertEqual(service.posted.values, service.reserved)
            }.result
            stream.cancel()
            _ = await stream.result
            await client.close()
            try result.get()
        }
    }

    func testOnlyFailedItemsPreviewAgain() async throws {
        let service = RoundService()
        service.posted.add(service.reserved[0])
        service.posted.add(service.reserved[1])
        service.failed.add(1)
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client)
            _ = try await desk.read()
            var values = form
            values["operation"] = service.groupID
            let receipt = try await desk.draft("load_operation", values: values)
            XCTAssertTrue(receipt.json.contains("retry_failed"))
            let preview = try await desk.propose("retry_failed")
            XCTAssertTrue(preview.json.contains("Sky 1"), preview.json)
            XCTAssertFalse(preview.json.contains("Sky 0"))
            XCTAssertTrue(service.sends.values.isEmpty)
        }
    }

    func testDirectionAndDeliveryUseTrustedFields() async throws {
        let service = RoundService()
        service.options.add(.decided)
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client)
            _ = try await desk.read()
            var values = form
            values["direction"] = "Match the horizon"
            _ = try await desk.draft("edit_round", values: values)
            fixture.device.permit(2)
            _ = try await desk.propose("approve_direction")
            let command = try XCTUnwrap(fixture.requests("/v1/commands/media_context_approve").first)
            XCTAssertEqual(command.fields["body"] as? String, values["direction"])
            _ = try await desk.draft("back", values: ["section": "links"])
            let result = try await desk.propose("send_result")
            XCTAssertTrue(result.json.contains("ART-1 · Queued"))
            XCTAssertTrue(result.json.contains("No acknowledgement reported"))
            XCTAssertEqual(service.sends.values, ["media_context_approve", "media_round_send_result"])
        }
    }

    func testLinkRequiresDisplayedSearchAndExactProject() async throws {
        let service = RoundService()
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client, place: .send_result)
            let initial = try await desk.read()
            XCTAssertTrue(initial.json.contains("find_tickets"))
            var values = form
            values["query"] = "Art"
            let result = try await desk.draft("find_tickets", values: values)
            values["ticket"] = try XCTUnwrap(display(result)["tickets"].array.first?["ref"].string)
            _ = try await desk.draft("edit_round", values: values)
            fixture.device.permit()
            _ = try await desk.propose("link_ticket")
            let request = try XCTUnwrap(fixture.requests("/v1/commands/media_round_link_task").first)
            XCTAssertEqual(request.fields["task_id"] as? String, "ticket")
            XCTAssertEqual(request.fields["round_id"] as? String, "round")
        }
    }

    func testDismissalInsideNativeConfirmationLeavesNoWork() async throws {
        let service = RoundService()
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client)
            _ = try await desk.read()
            desk.confirm = { [weak desk] _, _ in desk?.end(); return true }
            do {
                _ = try await desk.propose("close_round")
                XCTFail("Dismissal must revoke the visit")
            } catch ClientError.revoked {}
            XCTAssertTrue(service.sends.values.isEmpty)
            let left = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(left.isEmpty)
        }
    }
}
