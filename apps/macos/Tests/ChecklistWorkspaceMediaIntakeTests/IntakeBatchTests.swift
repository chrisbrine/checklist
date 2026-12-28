@testable import ChecklistTestFixtures
import ChecklistTransport
@testable import ChecklistWorkspaceMediaIntake
import XCTest

private final class IntakeBatch: Sendable {
    let base = IntakeFixture()
    let included: [String]
    let advance: Bool
    let confirmed = Record<Bool>()
    let approvals = Record<String>()

    init(count: Int, frozen: Bool = true, advance: Bool = false) {
        included = (1..<(count + 1)).map { "row-\($0)" }
        self.advance = advance
        base.active.add(true)
        confirmed.add(frozen)
    }

    private func page(after start: Int) -> [String: Any] {
        let committed = Set(base.capture.values.flatMap { $0 })
        let ids = included + ["skipped"]
        let rows = ids.dropFirst(start).prefix(50)
        let end = start + rows.count
        var result = base.plan
        result["rows"] = rows.map { row($0, done: committed.contains($0)) }
        result["row_count"] = ids.count
        result["remaining_row_ids"] = rows.filter { $0 != "skipped" && !committed.contains($0) }
        result["skipped_row_ids"] = rows.filter { $0 == "skipped" }
        result["committed_row_ids"] = rows.filter { committed.contains($0) }
        result["has_more"] = end < ids.count
        if end < ids.count { result["next_cursor"] = String(end) }
        result["revision"] = confirmed.values.count + base.capture.values.count
        result["state"] = committed.isEmpty ? "capturing" : "partial"
        if confirmed.values.last != true {
            result["state"] = "preview"
            result["confirmed_plan_id"] = nil
        }
        return result
    }

    private func row(_ id: String, done: Bool) -> [String: String] {
        ["id": id, "project_id": "p", "intake_id": "intake", "round_id": "round", "slot_id": "first",
         "title": "Scene", "disposition": id == "skipped" ? "skip" : "include",
         "capture_state": done ? "committed" : "uncommitted"]
    }

    func serve(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/queries/media_intake_get":
            let components = URLComponents(string: "?" + (request.query ?? ""))
            let cursor = components?.queryItems?.first { $0.name == "cursor" }?.value
            OwnerFixture.respond(reply, data: page(after: Int(cursor ?? "") ?? 0))
        case "/v1/commands/media_intake_confirm":
            confirmed.add(true)
            OwnerFixture.accept(request, using: service, reply, data: page(after: 0))
        case "/v1/commands/media_intake_capture":
            base.capture.add(request.fields["row_ids"] as? [String] ?? [])
            if advance { base.revisions.add(3) }
            OwnerFixture.accept(request, using: service, reply, data: page(after: 0))
        default: return base.serve(request, reply, service)
        }
        return true
    }
}

@MainActor
final class IntakeBatchTests: XCTestCase {
    private func open(_ fixture: OwnerFixture, _ model: IntakeBatch) async throws -> IntakeDesk {
        let desk = IntakeDesk(client: fixture.client, project: "p", authorized: { true },
                              changed: {}, destination: .intake(round: "round"))
        desk.dialogs.review = { title, _ in model.approvals.add(title); return true }
        _ = try await desk.read()
        return desk
    }

    func test201RowsNeedNewApprovalOnlyWhenRoundChanges() async throws {
        for changed in [true, false] {
            let model = IntakeBatch(count: 201, advance: changed)
            let fixture = try OwnerFixture(route: model.serve)
            try await fixture.withSession { _ in
                let desk = try await open(fixture, model)
                fixture.device.permit(2)
                let result = try await desk.propose("capture")
                XCTAssertEqual(model.approvals.values.count, 1)
                XCTAssertEqual(model.base.capture.values.count, changed ? 1 : 2)
                if changed {
                    XCTAssertTrue(result.json.contains("Capture stopped"))
                    XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
                    _ = try await desk.propose("capture")
                    XCTAssertEqual(model.approvals.values.count, 2)
                }
                XCTAssertEqual(model.base.capture.values.map(\.count), [200, 1])
                XCTAssertEqual(model.base.capture.values.flatMap { $0 }, model.included)
            }
        }
    }

    func testSavedSlotAndGroupBlockFrozenAndPreviewPlansAcrossReopen() async throws {
        for frozen in [true, false] {
            let model = IntakeBatch(count: 1, frozen: frozen)
            let fixture = try OwnerFixture(route: model.serve)
            try await fixture.withSession { _ in
                let desk = try await open(fixture, model)
                let action = frozen ? "capture" : "confirm"
                XCTAssertTrue(desk.current?.controls?.actions.contains(action) == true)
                let choices = try XCTUnwrap(desk.current?.controls?.display.choices["slot"])
                let alternate = try XCTUnwrap(choices.last)
                _ = try await desk.draft("select_slot", values: ["ref": alternate.ref])
                XCTAssertFalse(desk.current?.controls?.actions.contains(action) == true)
                _ = try await desk.draft("edit_row", values: ["group": "Changed"])
                desk.end()
                let reopened = try await open(fixture, model)
                XCTAssertEqual(reopened.current?.state.slot, "second")
                XCTAssertEqual(reopened.current?.state.fields["group"], "Changed")
                XCTAssertFalse(reopened.current?.controls?.actions.contains(action) == true)
                _ = try await reopened.propose(action)
                XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            }
        }
    }

    func testTwoOpenWindowsCannotConfirmOrCaptureOverAnUnappliedMapping() async throws {
        for frozen in [true, false] {
            let model = IntakeBatch(count: 2, frozen: frozen)
            let fixture = try OwnerFixture(route: model.serve)
            try await fixture.withSession { _ in
                let stale = try await open(fixture, model)
                let refreshing = try await open(fixture, model)
                let editing = try await open(fixture, model)
                let action = frozen ? "capture" : "confirm"
                let row = try XCTUnwrap(editing.current?.controls?.display.rows[1].ref)
                _ = try await editing.draft("select_row", values: ["ref": row])
                let slot = try XCTUnwrap(editing.current?.controls?.display.choices["slot"]?.last?.ref)
                _ = try await editing.draft("select_slot", values: ["ref": slot])
                _ = try await editing.draft("edit_row", values: ["group": "Bird"])
                editing.end()
                let rejected = try await stale.propose(action)
                XCTAssertTrue(rejected.json.contains("Another window"))
                _ = try await refreshing.read()
                for desk in [stale, refreshing] {
                    XCTAssertEqual(desk.current?.state.row["id"].string, "row-2")
                    XCTAssertEqual(desk.current?.state.slot, "second")
                    XCTAssertEqual(desk.current?.state.fields["group"], "Bird")
                    XCTAssertFalse(desk.current?.controls?.actions.contains(action) == true)
                }
                XCTAssertTrue(model.approvals.values.isEmpty)
                XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
                XCTAssertTrue(model.base.capture.values.isEmpty)
            }
        }
    }

    func testMappingSavedAfterAdmissionStopsSigning() async throws {
        let model = IntakeBatch(count: 1)
        let fixture = try OwnerFixture(route: model.serve)
        try await fixture.withSession { _ in
            let first = try await open(fixture, model)
            let second = try await open(fixture, model)
            let edit: @Sendable (OwnerIntent, String, String, InstallationScope) async throws -> OwnerIntent = { intent, _, _, _ in
                _ = try await second.draft("edit_row", values: ["group": "Late edit"])
                return intent
            }
            fixture.device.permit()
            let reply = try await ChecklistClient.$bindAdmission.withValue(edit) {
                try await first.propose("capture")
            }
            XCTAssertTrue(reply.json.contains("Late edit"))
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
            XCTAssertTrue(fixture.requests("/v1/commands/media_intake_capture").isEmpty)
            XCTAssertTrue(model.base.capture.values.isEmpty)
        }
    }

    func testRetryChecksOriginalPlanEditorWhileDisplayingReceipt() async throws {
        let model = IntakeBatch(count: 1)
        let lost = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == "/v1/commands/media_intake_capture" {
                lost.add(request.headers["checklist-command-id"] ?? "")
                reply.drop()
                return true
            }
            if let id = lost.values.first, request.path == "/v1/commands/" + id {
                reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
                return true
            }
            return model.serve(request, reply, service)
        }
        try await fixture.withSession { scope in
            let first = try await open(fixture, model)
            var other = try XCTUnwrap(first.current?.state)
            let editor = try other.editor(project: "p")
            other.fields["group"] = "Kept"
            fixture.device.permit()
            _ = try await first.propose("capture")
            first.end()
            try await fixture.client.storeDraft(other.draftBytes(), at: editor, in: scope)
            let receipt = try await open(fixture, model)
            _ = try await receipt.propose("retry_original")
            XCTAssertEqual(model.approvals.values.count, 1)
            XCTAssertEqual(lost.values.count, 1)
            let recovered = try await receipt.propose("check_receipt")
            XCTAssertTrue(recovered.json.contains("Kept"))
            XCTAssertTrue(receipt.current?.state.mappingChanged == true)
        }
    }

    func testFrozenPlansWithoutRemainingRowsDoNotOfferAnotherConfirmation() async throws {
        for count in [0, 1] {
            let model = IntakeBatch(count: count, frozen: false)
            let fixture = try OwnerFixture(route: model.serve)
            try await fixture.withSession { _ in
                let desk = try await open(fixture, model)
                fixture.device.permit(2)
                _ = try await desk.propose("confirm")
                if count > 0 { _ = try await desk.propose("capture") }
                desk.end()
                let next = try await open(fixture, model)
                let controls = try XCTUnwrap(next.current?.controls)
                XCTAssertTrue(controls.display.summary.contains("No rows left"))
                XCTAssertFalse(controls.actions.contains("confirm"))
                XCTAssertFalse(controls.actions.contains("capture"))
                XCTAssertTrue(controls.actions.contains("another"))
                XCTAssertEqual(controls.actions.contains("ready_set"), count == 1)
                XCTAssertEqual(fixture.requests("/v1/commands/media_intake_confirm").count, 1)
            }
        }
    }
}
