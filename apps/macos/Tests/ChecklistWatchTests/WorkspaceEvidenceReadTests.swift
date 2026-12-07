import Foundation
import XCTest
@testable import ChecklistApp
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

    func testAttachmentSheetShowsCurrentLocalReferenceAlongsideManagedCopies() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects/p/tickets/t":
                reply.json(["data": ["task": WatchFixture.record("t", "p", "active")]])
            case Self.attachmentsRoute:
                reply.json(["data": ["attachments": Self.attachments, "has_more": false, "next_cursor": NSNull()]])
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let detail = try await readAttachments(fixture)
        let rows = detail.sections["Attachments"]?["attachments"].array ?? []
        XCTAssertEqual(rows.count, 3)
        let labels = rows.map { DetailAttachmentMetadata(record: $0, ticket: .init("p", "t")).workspaceReferenceLabel }
        XCTAssertEqual(labels, ["Local file reference", nil, nil])
        let row = try XCTUnwrap(rows.first)
        XCTAssertNil(DetailAttachmentMetadata(record: row, ticket: .init("p", "foreign")).workspaceReferenceLabel)
    }

    func testUnavailableAttachmentProjectionSettlesWithoutRetry() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects/p/tickets/t":
                reply.json(["data": ["task": WatchFixture.record("t", "p", "active")]])
            case Self.attachmentsRoute: reply.send(501)
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let detail = try await readAttachments(fixture)
        XCTAssertNil(detail.issues["Attachments"])
        XCTAssertEqual(detail.sections["Attachments"], .null)
        XCTAssertEqual(fixture.server.requests.filter { $0.path == Self.attachmentsRoute }.count, 1)
    }

    private func readSource(_ id: String, fixture: WatchFixture) async throws -> WatchValue? {
        try await DetailSourceExecution(ticket: .init("p", "t"), execution: id).read(using: fixture.client)
    }

    private func readAttachments(_ fixture: WatchFixture) async throws -> WatchDetail {
        var navigation = WatchNavigation()
        navigation.open(.ticket(.init("p", "t")), source: .search)
        navigation.setPanel(.attachments)
        let entry = try XCTUnwrap(navigation.current)
        return try await WatchDetail.read(fixture.client, entry: entry, cursor: nil, generation: "1")
    }

    nonisolated private static var attachments: [[String: Any]] {
        let base: [String: Any] = ["project_id": "p", "task_id": "t", "revision": 3, "availability": "available"]
        let reference: [String: Any] = [
            "kind": "file", "machine_id": "fixture-machine", "workspace_revision": 2,
            "root_ref": "01234567-89ab-4cde-8f01-23456789abcd", "local_ref": "a69da486-639e-4f4a-86f5-c0587292e16c",
        ]
        return [
            base.merging(["id": "recorded", "mode": "external_reference", "local_reference": reference]) { _, value in value },
            base.merging(["id": "managed", "mode": "managed"]) { _, value in value },
            base.merging(["id": "historical", "mode": "external_reference"]) { _, value in value },
        ]
    }

    nonisolated private static let sourceRoute = "/v1/queries/source_execution_get"
    private static let attachmentsRoute = "/v1/projects/p/tickets/t/attachments"
}
