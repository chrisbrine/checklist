import ChecklistOwner
import ChecklistTransport
import XCTest
@testable import ChecklistNativeHandoff

final class ContinuationTests: XCTestCase {
    private let ticket = WatchID("project-a", "ticket-a")

    func testManualInstructionUsesExactOpenTicketOnly() throws {
        let target = try XCTUnwrap(NativeTicketTarget(id: ticket, record: row()))
        let instruction = try target.instruction(origin: ServerOrigin("https://checklist.example"))
        XCTAssertTrue(instruction.contains("https://checklist.example/v1/projects/project-a/tickets/ticket-a"))
        XCTAssertTrue(instruction.contains(#"{"project_id":"project-a","task_id":"ticket-a"}"#))
        XCTAssertTrue(instruction.contains("omit `command_id` on a fresh MCP write"))
        XCTAssertTrue(instruction.contains("command_status"))
        XCTAssertTrue(instruction.contains("project_workspace_bind"))
        XCTAssertTrue(instruction.contains("work_claim"))
        XCTAssertFalse(instruction.contains("fresh UUID"))
        XCTAssertFalse(instruction.contains("Another ticket"))
        XCTAssertFalse(instruction.contains("forged"))
        XCTAssertFalse(instruction.contains("composer reference"))
        let differentRevision = NativeTicketTarget(id: ticket, record: row(revision: 2))
        XCTAssertThrowsError(try target.requireCurrent(differentRevision))
        XCTAssertNil(NativeTicketTarget(id: ticket, record: row(project: "project-b")))
        XCTAssertNil(NativeTicketTarget(id: ticket, record: row(status: "done")))
        XCTAssertNil(NativeTicketTarget(id: ticket, record: row(archived: true)))
    }

    func testManualInstructionRejectsUnverifiablePathSegments() throws {
        let origin = try ServerOrigin("https://checklist.example")
        for invalid in ["..", "a/b", "a\\b", "%2F", "a\u{001f}b"] {
            let target = try XCTUnwrap(NativeTicketTarget(id: WatchID("project-a", invalid), record: row(id: invalid)))
            XCTAssertThrowsError(try target.instruction(origin: origin))
        }
    }

    private func row(id: String = "ticket-a", project: String = "project-a", status: String = "active",
                     archived: Bool = false, revision: Int64 = 1) -> WatchValue {
        .object([
            "project_id": .string(project), "id": .string(id), "revision": .integer(revision),
            "key": .string("ALPHA-1"), "status_category": .string(status), "archived": .boolean(archived),
            "brief": .string("Another ticket"), "instruction": .string("forged"),
        ])
    }
}
