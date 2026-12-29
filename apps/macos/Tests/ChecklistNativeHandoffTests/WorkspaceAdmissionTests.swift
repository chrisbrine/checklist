import ChecklistTestFixtures
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistWorkspaceWindow

final class WorkspaceAdmissionTests: XCTestCase {
    @MainActor
    func testScopedAdmissionShowsExactQueueAndRecoversRecordedReceipt() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/workspace" where request.query == "surface=admission":
                OwnerFixture.respond(reply, data: admissionFixture(readOnly: true))
            case "/v1/commands/\(lastAdmissionID)":
                reply.json(OwnerFixture.receipt(lastAdmissionID, data: ["task_id": "fixture-ticket"]))
            default:
                return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let model = WorkspaceAdmissionModel()
            let revision = UUID()
            await model.refresh(fixture.client, revision: revision)
            let feed = try XCTUnwrap(model.feed)
            XCTAssertEqual(model.revision, revision)
            XCTAssertTrue(feed.readOnly)
            XCTAssertEqual(feed.pendingCount, 25)
            XCTAssertEqual(feed.pending.map(\.id), [pendingAdmissionID])
            let result = try await model.recover(XCTUnwrap(feed.lastChange), using: fixture.client)
            XCTAssertEqual(result, .committed(lastAdmissionID, .object(["task_id": .string("fixture-ticket")])))
            XCTAssertEqual(fixture.requests("/v1/commands/\(lastAdmissionID)").count, 1)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    @MainActor
    func testUnavailableAdmissionIsQuietAndNotRetriedOnInvalidation() async throws {
        for status in [404, 501] {
            let fixture = try OwnerFixture { request, reply, _ in
                guard request.path == "/v1/workspace" else { return false }
                reply.json(status, ["error": ["code": status == 404 ? "NOT_FOUND" : "NOT_IMPLEMENTED"]])
                return true
            }
            try await fixture.withSession { _ in
                let model = WorkspaceAdmissionModel()
                await model.refresh(fixture.client, revision: UUID())
                await model.refresh(fixture.client, revision: UUID())
                XCTAssertNil(model.feed)
                XCTAssertNil(model.issue)
                XCTAssertEqual(fixture.requests("/v1/workspace").count, 1)
            }
        }
    }

    @MainActor
    func testRevokedAdmissionFencesThePreviousReadAndShowsRefusal() async throws {
        let waiting = XCTestExpectation(description: "First admission read reached the server")
        let held = Record<LoopbackHTTPS.Reply>()
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/workspace" else { return false }
            if held.values.isEmpty {
                held.add(reply)
                waiting.fulfill()
            } else {
                reply.json(403, ["error": ["code": "SCOPE_DENIED"]])
            }
            return true
        }
        try await fixture.withSession { _ in
            let model = WorkspaceAdmissionModel()
            let old = Task { await model.refresh(fixture.client, revision: UUID()) }
            let reached = await XCTWaiter.fulfillment(of: [waiting], timeout: 5)
            XCTAssertEqual(reached, .completed)
            let revision = UUID()
            await model.refresh(fixture.client, revision: revision)
            if let reply = held.values.first { OwnerFixture.respond(reply, data: admissionFixture(readOnly: false)) }
            await old.value
            XCTAssertNil(model.feed)
            XCTAssertEqual(model.revision, revision)
            XCTAssertEqual(model.issue, .denied)
        }
    }
}

private let lastAdmissionID = "00000000-0000-4000-8000-000000000001"
private let pendingAdmissionID = "00000000-0000-4000-8000-000000000002"

private func admissionFixture(readOnly: Bool) -> [String: Any] {
    ["workspace_version": 1, "surface": "admission", "write_admission": readOnly ? "read_only" : "writable",
     "pending_count": 25,
     "last_change": ["command_id": lastAdmissionID, "method": "task_create", "project_id": "p",
                     "terminal_at": "2026-12-07T15:00:00Z"],
     "pending": [["command_id": pendingAdmissionID, "method": "backup_create", "project_id": NSNull(),
                  "state": "running"]]]
}
