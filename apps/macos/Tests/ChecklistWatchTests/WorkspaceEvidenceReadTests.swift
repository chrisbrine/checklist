import Foundation
import XCTest
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistListOptions
@testable import ChecklistMedia
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTicketActions
@testable import ChecklistTrustedControls
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow
@testable import ChecklistDetailFeatures
import ChecklistTransport

@MainActor
final class WorkspaceEvidenceReadTests: XCTestCase {
    func testSourceInspectionUsesExactProjectAndExecutionAndKeepsRefusals() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            guard request.method == "GET", request.path == Self.sourceRoute else { return false }
            let args = WatchFixture.args(request)
            guard args["project_id"] == "p", let execution = args["execution_id"] else { reply.send(400); return true }
            switch execution {
            case "older": reply.send(404)
            case "unimplemented": reply.send(501)
            case "denied": reply.json(403, ["error": ["code": "SCOPE_DENIED"]])
            default:
                let task = execution == "foreign" ? "other" : "t"
                reply.json(["data": ["id": execution, "project_id": "p", "task_id": task,
                                     "revision": 2, "state": "completed", "output_sha256": "retained-digest"]])
            }
            return true
        }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let record = try await readSource("execution", fixture: fixture)
        XCTAssertEqual(record?["revision"].integer, 2)
        XCTAssertEqual(record?["output_sha256"].string, "retained-digest")
        for id in ["older", "unimplemented"] {
            let unavailable = try await readSource(id, fixture: fixture)
            XCTAssertNil(unavailable)
        }
        for (id, issue) in [("foreign", WatchIssue.changed), ("denied", .denied)] {
            do {
                _ = try await readSource(id, fixture: fixture)
                XCTFail("Expected a stale or refused source inspection")
            } catch { XCTAssertEqual(WatchIssue(error), issue) }
        }
        XCTAssertEqual(fixture.server.requests.filter { $0.path == Self.sourceRoute }.count, 5)
    }

    private func readSource(_ id: String, fixture: WatchFixture) async throws -> WatchValue? {
        try await DetailSourceExecution(ticket: .init("p", "t"), execution: id).read(using: fixture.client)
    }

    nonisolated private static let sourceRoute = "/v1/queries/source_execution_get"
}
