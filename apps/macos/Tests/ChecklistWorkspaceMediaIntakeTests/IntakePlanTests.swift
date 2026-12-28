import ChecklistTransport
@testable import ChecklistWorkspaceMediaIntake
import XCTest

final class IntakePlanTests: XCTestCase {
    func testCaptureAndResolutionRequireExactRowsAndSlots() throws {
        let slot = WatchValue.object(["id": .string("video")])
        let row = WatchValue.object(["id": .string("source"), "capture_state": .string("uncommitted")])
        var state = IntakeState()
        state.round = .object(["type_revision": .object(["schema": .object(["slots": .array([slot])])])])
        state.selectRow(row)
        let plan = IntakePlan(id: "i", record: .null, rows: [row], remaining: [], skipped: 0)
        state.slot = "other"
        XCTAssertThrowsError(try plan.resolution(state, include: true))
        state.slot = "video"
        state.fields["group"] = "cast"
        let included = try plan.resolution(state, include: true).array.first
        XCTAssertEqual(included?["slot_id"].string, "video")
        XCTAssertEqual(included?["group_id"].string, "cast")
        let skipped = try plan.resolution(state, include: false)
        XCTAssertEqual(skipped, .array([.object(["row_id": .string("source"), "disposition": .string("skip")])]))
        state.row = .object(["id": .string("source"), "capture_state": .string("committed")])
        XCTAssertThrowsError(try plan.resolution(state, include: true))
    }

    func testDraftScopeChangesWithRoundAndPlan() throws {
        var state = IntakeState()
        state.section = .source
        state.round = .object(["id": .string("a"), "revision": .integer(2)])
        let first = try state.editor(project: "p")
        state.round = .object(["id": .string("a"), "revision": .integer(3)])
        XCTAssertNotEqual(first, try state.editor(project: "p"))
        let second = try state.editor(project: "p")
        state.plan = .init(id: "other", record: .null, rows: [], remaining: [], skipped: 0)
        XCTAssertNotEqual(second, try state.editor(project: "p"))
    }

    func testRequiredTSVTextAndRetirementEffectAreExplicit() throws {
        var state = IntakeState()
        state.start(.source)
        state.input = .tsv
        let instructions = IntakeControls(state).display.summary
        XCTAssertTrue(instructions.contains("Required column · text"))
        XCTAssertTrue(instructions.contains("Optional columns · title, slot, group"))
        state.type = .object(["id": .string("t"), "title": .string("Animation"), "revision": .integer(2)])
        let command = try state.request("retire")
        XCTAssertTrue(command.detail.contains("Animation"))
        XCTAssertTrue(command.detail.contains("History and originals will be kept"))
    }
}
