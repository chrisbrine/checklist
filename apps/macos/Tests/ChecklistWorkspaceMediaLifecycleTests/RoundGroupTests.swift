import ChecklistMedia
import ChecklistTransport
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceMediaLifecycle

extension MediaLifecycleTests {
    func testUnspecifiedCharacterIsNotEveryCharacter() async throws {
        let service = RoundService()
        service.options.add(.missingCharacter)
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client)
            let page = try display(await desk.read())
            let groups = page["groups"].array
            XCTAssertEqual(groups.count, 2)
            var draft = form
            draft["mode"] = "group"
            draft["group"] = try XCTUnwrap(groups.first { $0["title"].string == "Unspecified › Walk" }?["ref"].string)
            let preview = try await desk.draft("preview_group", values: draft)
            XCTAssertTrue(preview.json.contains("Sky 0"))
            XCTAssertFalse(preview.json.contains("Sky 1"))
            fixture.device.permit()
            _ = try await desk.propose("prepare_group")
            let post = try XCTUnwrap(fixture.requests("/v1/commands/media_bulk_prepare").first)
            let rows = try XCTUnwrap(post.fields["items"] as? [[String: Any]])
            XCTAssertEqual(rows.compactMap { $0["item_id"] as? String }, ["item-0"])
        }
    }

    func testPreparedGroupStopsBeforeSendingChangedPart() async throws {
        for change in [RoundService.Scenario.relinked, .newDigest, .closed, .afterFirst] {
            let service = RoundService()
            let fixture = try service.fixture()
            try await fixture.withSession { _ in
                let desk = makeDesk(fixture.client)
                _ = try await desk.read()
                var draft = form
                draft["mode"] = "all"
                _ = try await desk.draft("preview_group", values: draft)
                fixture.device.permit(3)
                _ = try await desk.propose("prepare_group")
                service.options.add(change)
                let stopped = try await desk.propose("resume_group")
                XCTAssertTrue(stopped.json.contains("Stopped"), stopped.json)
                XCTAssertEqual(service.posted.values, change == .afterFirst ? [service.reserved[0]] : [])
            }
        }
    }

    func testAllSkippedPreviewHasNoPrepareControl() async throws {
        let service = RoundService()
        service.options.add(.withoutTakes)
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client)
            _ = try await desk.read()
            var draft = form
            draft["mode"] = "all"
            let result = try await desk.draft("preview_group", values: draft)
            XCTAssertTrue(result.json.contains("2 skipped · need an exact take choice"), result.json)
            XCTAssertTrue(result.json.contains("Skipped · Sky 0"))
            XCTAssertTrue(result.json.contains("Skipped · Sky 1"))
            XCTAssertFalse(result.json.contains("prepare_group"))
            XCTAssertTrue(result.json.contains("back"))
            XCTAssertTrue(service.sends.values.isEmpty)
        }
    }

    func testPendingAndUnsentAreNamedSeparatelyWithoutDisclosingNotes() throws {
        let fixture = try RoundService().fixture()
        defer { fixture.server.close() }
        let api = MediaClient(client: fixture.client, project: "p")
        let query = MediaBulkSelection(api: api, round: "round", list: .null, explicit: nil, filter: .null)
        let snapshot = try wire(["entries": [["item_id": "1", "title": "Sky"], ["item_id": "2", "title": "Cloud"]]])
        let shown = try MediaBulkPreview(snapshot: snapshot, query: query,
                                         choice: .init(disposition: .accepted, note: "", undecidedOnly: false),
                                         drafts: ["1".opaqueID: .object(["note": .string("private")])], open: ["2".opaqueID])
        let lines = RoundVisit.omissionLines(shown)
        XCTAssertTrue(lines.contains("1 skipped · have an unsent note"))
        XCTAssertTrue(lines.contains("1 skipped · have a decision that is not settled"))
        XCTAssertTrue(lines.contains("Skipped · Sky"))
        XCTAssertTrue(lines.contains("Skipped · Cloud"))
        XCTAssertFalse(lines.joined().contains("private"))
    }
}
