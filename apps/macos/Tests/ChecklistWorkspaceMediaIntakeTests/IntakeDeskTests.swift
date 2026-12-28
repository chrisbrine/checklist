@testable import ChecklistTestFixtures
import ChecklistTransport
import ChecklistWorkspaceAdminHost
@testable import ChecklistWorkspaceMediaIntake
import XCTest

@MainActor
final class IntakeDeskTests: XCTestCase {
    private func make(_ client: ChecklistClient, _ destination: IntakeDestination = .newItem(round: "round")) -> IntakeDesk {
        let desk = IntakeDesk(client: client, project: "p", authorized: { true }, changed: {}, destination: destination)
        desk.dialogs.review = { _, _ in true }
        return desk
    }

    private func read(_ page: AdminSnapshot) throws -> WatchValue {
        try JSONDecoder().decode(WatchValue.self, from: Data(page.json.utf8))
    }

    private func choice(_ page: AdminSnapshot, _ key: String, _ index: Int) throws -> [String: String] {
        let options = try read(page)["display"]["choices"][key].array
        return ["ref": try XCTUnwrap(options.dropFirst(index).first).requiredText("ref")]
    }

    private func prepare(_ desk: IntakeDesk) async throws {
        let page = try await desk.read()
        XCTAssertFalse(page.json.contains("private-round"))
        let saved = try await desk.draft("edit_title", values: ["title": "Scene"])
        XCTAssertTrue(saved.json.contains("Scene"))
    }

    func testRetiredTypeOpensOnlyItsExactRetainedRoundWithoutSigning() async throws {
        let model = IntakeFixture()
        model.retired.add(true)
        let fixture = try OwnerFixture(route: model.serve)
        try await fixture.withSession { _ in
            let desk = make(fixture.client, .reviewTypes)
            var opened: [String] = []
            desk.openRetainedRound = { opened.append($0) }
            let initial = try await desk.read()
            let offered = try read(initial)["proposals"].array.compactMap(\.string)
            XCTAssertTrue(offered.contains("open_retained_round"))
            XCTAssertFalse(offered.contains("new_round"))
            XCTAssertFalse(offered.contains("links"))
            _ = try await desk.propose("open_retained_round")
            XCTAssertEqual(opened, ["round"])
            model.revisions.add(5)
            let changed = try await desk.propose("open_retained_round")
            XCTAssertEqual(try read(changed)["status"].string, "stale")
            XCTAssertEqual(opened, ["round"])
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testRevisionChangeDuringConfirmationCancelsBeforeAdmission() async throws {
        let model = IntakeFixture()
        let fixture = try OwnerFixture(route: model.serve)
        try await fixture.withSession { _ in
            let desk = make(fixture.client)
            try await prepare(desk)
            desk.dialogs.review = { _, _ in model.revisions.add(5); return true }
            let page = try await desk.propose("create_item")
            XCTAssertEqual(try read(page)["status"].string, "stale")
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            XCTAssertTrue(model.itemCommand.values.isEmpty)
        }
    }

    func testAnotherWindowKeepsItsDraftOnOlderSaveAndReceipt() async throws {
        let model = IntakeFixture()
        let fixture = try OwnerFixture(route: model.serve)
        try await fixture.withSession { _ in
            let first = make(fixture.client)
            try await prepare(first)
            let older = make(fixture.client)
            _ = try await older.read()
            let other = make(fixture.client)
            _ = try await other.read()
            _ = try await other.draft("edit_title", values: ["title": "Newer"])
            let stale = try await older.draft("edit_title", values: ["title": "Late"])
            XCTAssertEqual(try read(stale)["status"].string, "stale")
            fixture.device.permit()
            let receipt = try await first.propose("create_item")
            XCTAssertEqual(try read(receipt)["status"].string, "recorded")
            let restored = try await make(fixture.client).read()
            XCTAssertEqual(try read(restored)["display"]["fields"]["title"].string, "Newer")
        }
    }

    func testReviewAndItemLinkBindNativeTargets() async throws {
        let model = IntakeFixture()
        let fixture = try OwnerFixture(route: model.serve)
        try await fixture.withSession { _ in
            let types = make(fixture.client, .reviewTypes)
            _ = try await types.read()
            let review = try await types.propose("review")
            XCTAssertTrue(review.json.contains("Story"))
            XCTAssertFalse(review.json.contains("private-observation"))
            fixture.device.permit(2)
            _ = try await types.propose("adopt")
            let adoption = try XCTUnwrap(fixture.requests("/v1/commands/media_type_adopt").first)
            XCTAssertEqual(adoption.fields["observed_type_token"] as? String, "private-observation")
            XCTAssertEqual(adoption.fields["type_revision_id"] as? String, "rev")
            let desk = make(fixture.client, .linkItemTicket(round: "round", item: "one"))
            let page = try await desk.read()
            _ = try await desk.draft("select_ticket", values: choice(page, "ticket", 0))
            _ = try await desk.propose("link")
            let request = try XCTUnwrap(fixture.requests("/v1/commands/media_item_link_task").first)
            XCTAssertEqual(request.fields["task_id"] as? String, "t")
            XCTAssertEqual(request.fields["item_id"] as? String, "one")
            XCTAssertEqual(request.fields["round_id"] as? String, "round")
        }
    }

    func testFinderCancellationAndDisplayNeverExposeLocalPaths() async throws {
        let fixture = try OwnerFixture(route: IntakeFixture().serve)
        try await fixture.withSession { _ in
            let desk = make(fixture.client, .intake(round: "round"))
            let page = try await desk.read()
            _ = try await desk.draft("select_source", values: choice(page, "source", 2))
            desk.dialogs.picker = { nil }
            let cancelled = try await desk.propose("choose_files")
            XCTAssertEqual(try read(cancelled)["status"].string, "cancelled")
            XCTAssertFalse(cancelled.json.contains("\"preview\""))
            desk.dialogs.picker = { [intakeFixtureFile] }
            let chosen = try await desk.propose("choose_files")
            XCTAssertTrue(chosen.json.contains(intakeFixtureFile.lastPathComponent))
            XCTAssertFalse(chosen.json.contains("ChecklistOwnerActionsTests"))
            desk.dialogs.review = { _, _ in false }
            let stopped = try await desk.propose("preview")
            XCTAssertEqual(try read(stopped)["status"].string, "cancelled")
            XCTAssertTrue(fixture.requests("/v1/projects/p/uploads").isEmpty)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testCancelAndRevocationDiscardProtectedStateButPreserveScopedDraft() async throws {
        let model = IntakeFixture()
        let fixture = try OwnerFixture(route: model.serve)
        try await fixture.withSession { _ in
            let allowed = Record<Bool>()
            let desk = IntakeDesk(client: fixture.client, project: "p", authorized: { allowed.values.isEmpty },
                                  changed: {}, destination: .newItem(round: "round"))
            try await prepare(desk)
            desk.dialogs.review = { _, _ in false }
            let cancelled = try await desk.propose("create_item")
            XCTAssertEqual(try read(cancelled)["status"].string, "cancelled")
            allowed.add(false)
            do { _ = try await desk.read(); XCTFail("Access lost") }
            catch { XCTAssertNil(desk.current) }
            desk.end()
            desk.end()
            let next = try await make(fixture.client).read()
            XCTAssertEqual(try read(next)["display"]["fields"]["title"].string, "Scene")
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testRepeatedPressAndLostReplyResumeOriginalAfterRestart() async throws {
        let model = IntakeFixture()
        model.drop.add(true)
        let fixture = try OwnerFixture(route: model.serve)
        try await fixture.withSession { _ in
            let desk = make(fixture.client)
            try await prepare(desk)
            fixture.device.permit()
            let pending = try await desk.propose("create_item")
            XCTAssertEqual(try read(pending)["status"].string, "pending")
            _ = try await desk.propose("create_item")
            XCTAssertEqual(model.itemCommand.values.count, 1)
            desk.end()
            await fixture.client.close()
            let client = try await fixture.reopen()
            let reopened = make(client)
            let page = try await reopened.read()
            XCTAssertEqual(try read(page)["display"]["section"].string, "receipt")
            let result = try await reopened.propose("check_receipt")
            XCTAssertEqual(try read(result)["status"].string, "recorded")
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
            let pendingIDs = try await client.pendingCommandIDs()
            XCTAssertTrue(pendingIDs.isEmpty)
            await client.close()
        }
    }

}

extension IntakeDeskTests {
    func testAbsentCommandAfterRestartRestoresDraftOnlyOnAuthoritativeReply() async throws {
        let model = IntakeFixture()
        model.drop.add(true)
        let proven = Record<Bool>()
        let fixture = try OwnerFixture { request, reply, service in
            guard let id = model.itemCommand.values.first, request.path == "/v1/commands/" + id
            else { return model.serve(request, reply, service) }
            let headers = proven.values.isEmpty ? [:] : ["Cache-Control": "no-store"]
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: headers)
            return true
        }
        try await fixture.withSession { _ in
            let desk = make(fixture.client)
            try await prepare(desk)
            let feature = try XCTUnwrap(desk.current?.feature)
            fixture.device.permit()
            _ = try await desk.propose("create_item")
            desk.end()
            await fixture.client.close()
            model.revisions.add(8)
            let client = try await fixture.reopen()
            let next = make(client)
            _ = try await next.read()
            let uncertain = try await next.propose("check_receipt")
            XCTAssertEqual(try read(uncertain)["status"].string, "pending")
            let refusedRetry = try await next.propose("retry_original")
            XCTAssertEqual(try read(refusedRetry)["status"].string, "pending")
            let retained = try await client.featureCommand(for: feature)
            XCTAssertEqual(retained?.id, model.itemCommand.values.first)
            proven.add(true)
            let absent = try await next.propose("check_receipt")
            XCTAssertEqual(try read(absent)["status"].string, "stale")
            XCTAssertEqual(try read(absent)["display"]["fields"]["title"].string, "Scene")
            XCTAssertEqual(next.current?.state.round["revision"].integer, 8)
            let cleared = try await client.featureCommand(for: feature)
            XCTAssertNil(cleared)
            XCTAssertEqual(model.itemCommand.values.count, 1)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
            await client.close()
        }
    }

    private func activePlan(_ body: (IntakeFixture, OwnerFixture, IntakeDesk, AdminSnapshot) async throws -> Void) async throws {
        let model = IntakeFixture()
        model.active.add(true)
        let fixture = try OwnerFixture(route: model.serve)
        try await fixture.withSession { _ in
            let desk = make(fixture.client, .intake(round: "round"))
            let page = try await desk.read()
            try await body(model, fixture, desk, page)
        }
    }

    func testResumeIncludesOnlyRemainingOriginalIDs() async throws {
        try await activePlan { model, fixture, desk, page in
            let display = try read(page)["display"]
            XCTAssertTrue(display["summary"].string?.contains("1 skipped") == true)
            let skipped = try XCTUnwrap(display["rows"].array.dropFirst().first)
            XCTAssertTrue(skipped["detail"].string?.hasPrefix("Skip") == true)
            XCTAssertFalse(page.json.contains(fixtureDigest))
            XCTAssertFalse(page.json.contains("frozen"))
            fixture.device.permit()
            let result = try await desk.propose("capture")
            XCTAssertEqual(model.capture.values, [["left"]])
            XCTAssertEqual(try read(result)["status"].string, "recorded")
            XCTAssertFalse(result.json.contains("\"capture\""))
        }
    }

    func testChangedPlanOrReadySetCannotBeSigned() async throws {
        try await activePlan { model, fixture, desk, _ in
            model.plans.add(String(repeating: "b", count: 64))
            let stale = try await desk.propose("capture")
            XCTAssertEqual(try read(stale)["status"].string, "stale")
            let publish = make(fixture.client, .publish(round: "round"))
            let preview = try await publish.read()
            XCTAssertTrue(preview.json.contains("First take"))
            XCTAssertFalse(preview.json.contains("private-window"))
            model.published.add(String(repeating: "c", count: 64))
            let changed = try await publish.propose("publish")
            XCTAssertEqual(try read(changed)["status"].string, "stale")
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testTSVAndSlotMappingUseSignedNativeCommands() async throws {
        let model = IntakeFixture()
        let fixture = try OwnerFixture(route: model.serve)
        try await fixture.withSession { _ in
            let desk = make(fixture.client, .intake(round: "round"))
            let page = try await desk.read()
            let tsv = try await desk.draft("select_source", values: choice(page, "source", 1))
            XCTAssertEqual(try read(tsv)["display"]["summary"].string,
                           "Required columns · text, character\nOptional columns · title, slot, group")
            _ = try await desk.draft("edit_source", values: ["text": "character\ttext\nBird\tFly"])
            fixture.device.permit(2)
            let plan = try await desk.propose("preview")
            let sent = try XCTUnwrap(fixture.requests("/v1/commands/media_intake_preview").first)
            XCTAssertEqual(sent.fields["tsv"] as? String, "character\ttext\nBird\tFly")
            _ = try await desk.draft("select_slot", values: choice(plan, "slot", 1))
            _ = try await desk.draft("edit_row", values: ["group": "Bird"])
            _ = try await desk.propose("include")
            let change = try XCTUnwrap(fixture.requests("/v1/commands/media_intake_revise").first)
            let row = try XCTUnwrap((change.fields["resolutions"] as? [[String: String]])?.first)
            XCTAssertEqual(row, ["slot_id": "second", "row_id": "left", "group_id": "Bird", "disposition": "include"])
        }
    }

    func testPublicationRequiresNativeConfirmationAndExactSelection() async throws {
        let model = IntakeFixture()
        let fixture = try OwnerFixture(route: model.serve)
        try await fixture.withSession { _ in
            let desk = make(fixture.client, .publish(round: "round"))
            _ = try await desk.read()
            desk.dialogs.review = { _, _ in false }
            _ = try await desk.propose("publish")
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            desk.dialogs.review = { _, detail in detail.contains("First take") }
            fixture.device.permit()
            let page = try await desk.propose("publish")
            XCTAssertEqual(try read(page)["status"].string, "recorded")
            let request = try XCTUnwrap(fixture.requests("/v1/commands/media_round_publish").first)
            let items = try XCTUnwrap(request.fields["items"] as? [[String: Any]])
            XCTAssertEqual(items.first?["target_id"] as? String, "draft")
            XCTAssertEqual(items.first?["review_basis_signature"] as? String, fixtureDigest)
        }
    }
}

extension IntakeDeskTests {
    func testNewRoundRefreshKeepsScopeUntilSameTitleTypeIsReplaced() async throws {
        let model = IntakeFixture()
        let fixture = try OwnerFixture { request, reply, service in
            var second = model.type
            second["id"] = "other"
            if request.path == "/v1/queries/media_navigation" {
                OwnerFixture.respond(reply, data: ["types": [model.type, second], "revision": 1])
                return true
            }
            if request.path == "/v1/queries/media_type_get", request.query?.contains("other") == true {
                OwnerFixture.respond(reply, data: second)
                return true
            }
            return model.serve(request, reply, service)
        }
        try await fixture.withSession { _ in
            let desk = make(fixture.client, .newRound(type: "type"))
            let first = try await desk.read()
            let original = try read(first)["display"].requiredText("scope")
            let saved = try await desk.draft("edit_title", values: ["title": "Scene"])
            let refreshed = try await desk.read()
            XCTAssertEqual(try read(saved)["display"]["scope"].string, original)
            XCTAssertEqual(try read(refreshed)["display"]["scope"].string, original)
            XCTAssertNotEqual(try choice(first, "type", 0), try choice(refreshed, "type", 0))
            let switched = try await desk.draft("select_type", values: choice(refreshed, "type", 1))
            XCTAssertEqual(try read(first)["display"]["typeName"], try read(switched)["display"]["typeName"])
            XCTAssertNotEqual(try read(switched)["display"].requiredText("scope"), original)
            XCTAssertEqual(desk.current?.state.type["id"].string, "other")
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testPastedSourceScopeSurvivesRefreshAndRotatesOnSelectionOrVisit() async throws {
        let fixture = try OwnerFixture(route: IntakeFixture().serve)
        try await fixture.withSession { _ in
            let desk = make(fixture.client, .intake(round: "round"))
            let first = try await desk.read()
            let original = try read(first)["display"].requiredText("scope")
            let saved = try await desk.draft("edit_source", values: ["text": "Scene"])
            let refreshed = try await desk.read()
            XCTAssertEqual(try read(saved)["display"]["scope"].string, original)
            XCTAssertEqual(try read(refreshed)["display"]["scope"].string, original)
            XCTAssertNotEqual(try choice(first, "source", 0), try choice(refreshed, "source", 0))
            let tsv = try await desk.draft("select_source", values: choice(refreshed, "source", 1))
            let next = try read(tsv)["display"].requiredText("scope")
            XCTAssertNotEqual(original, next)
            let back = try await desk.draft("select_source", values: choice(tsv, "source", 0))
            let restored = try read(back)["display"].requiredText("scope")
            XCTAssertNotEqual(restored, original)
            XCTAssertEqual(try read(back)["display"]["fields"]["text"].string, "Scene")
            desk.end()
            let reopened = try await desk.read()
            XCTAssertNotEqual(try read(reopened)["display"].requiredText("scope"), restored)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }
}
