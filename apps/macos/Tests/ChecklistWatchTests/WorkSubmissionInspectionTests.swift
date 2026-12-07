import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport
@testable import ChecklistWatchCore
@testable import ChecklistWorkReview

@MainActor
final class WorkSubmissionInspectionTests: XCTestCase {
    func testInspectionPagesAppendExactRecordedTargetsForOneSubmission() async throws {
        let reads = Record<String>()
        let fixture = try WatchFixture { request, reply, _ in InspectionFixture.respond(request, reply, reads: reads) }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let query = InspectionFixture.query("earlier")
        let first = try await query.read(using: fixture.client)
        let starting = try XCTUnwrap(first)
        XCTAssertEqual(starting.end, 50)
        XCTAssertEqual(starting.next, "record-50")
        do {
            _ = try await InspectionFixture.query("another").read(using: fixture.client, after: starting)
            XCTFail("Expected a continuation for another submission to be rejected locally")
        } catch { XCTAssertEqual(WatchIssue(error), .changed) }
        let second = try await query.read(using: fixture.client, after: starting)
        let complete = try XCTUnwrap(second)
        XCTAssertEqual(complete.rows.count, 51)
        XCTAssertNil(complete.next)
        let retained = try XCTUnwrap(WorkArtifactReferences.Kind.inspection.target(complete.rows[0], ticket: query.ticket))
        XCTAssertTrue(retained.isRetained)
        XCTAssertEqual(retained.objectVersion, 2)
        let missing = try XCTUnwrap(complete.rows.last)
        XCTAssertNil(WorkArtifactReferences.Kind.inspection.target(missing, ticket: query.ticket))
        XCTAssertEqual(missing["availability_label"].string, "file not retained")
        XCTAssertEqual(missing["recorded_at"].string, "2026-12-02T10:00:00Z")
        XCTAssertEqual(reads.values, ["earlier:first", "earlier:record-50"])
    }

    func testInspectionAbsenceIsQuietAndRefusedOrChangedDataNeverOpens() async throws {
        let reads = Record<String>()
        let fixture = try WatchFixture { request, reply, _ in InspectionFixture.respond(request, reply, reads: reads) }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        for manifest in ["absent", "not-implemented"] {
            let result = try await InspectionFixture.query(manifest).read(using: fixture.client)
            XCTAssertNil(result)
        }
        for (manifest, issue) in [("refused", WatchIssue.denied), ("foreign", .changed), ("changed", .changed)] {
            do {
                _ = try await InspectionFixture.query(manifest).read(using: fixture.client)
                XCTFail("Expected an exact scoped refusal for \(manifest)")
            } catch { XCTAssertEqual(WatchIssue(error), issue) }
        }
        XCTAssertEqual(reads.values, ["absent:first", "not-implemented:first", "refused:first", "foreign:first", "changed:first"])
    }
}

private enum InspectionFixture {
    static func query(_ manifest: String) -> WorkSubmissionInspectionQuery {
        .init(ticket: .init("p", "ticket"), revision: 4, manifest: manifest.opaqueID)
    }

    static func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, reads: Record<String>) -> Bool {
        if request.method == "GET", request.path == "/v1/projects" {
            WatchFixture.projects(reply)
            return true
        }
        if request.method == "GET", request.path == "/v1/tickets" {
            reply.json(WatchFixture.page(tasks: []))
            return true
        }
        let args = WatchFixture.args(request)
        guard request.path == "/v1/projects/p/tickets/ticket/context", request.method == "GET",
              request.headers["authorization"] != nil, args["detail_level"] == "full", args["expected_revision"] == "4",
              let manifest = args["inspection_manifest_id"] else { return false }
        let cursor = args["history_cursor"] ?? "first"
        reads.add(manifest + ":" + cursor)
        switch manifest {
        case "absent": reply.send(404)
        case "not-implemented": reply.send(501)
        case "refused": reply.json(404, ["error": ["code": "SCOPE_DENIED"]])
        case "foreign": page(reply, manifest: manifest, rows: [target(0, project: "foreign")], offset: 0, total: 1)
        case "changed": page(reply, manifest: "replaced", rows: [target(0)], offset: 0, total: 1)
        default: pagedReply(reply, manifest: manifest, cursor: cursor)
        }
        return true
    }

    private static func pagedReply(_ reply: LoopbackHTTPS.Reply, manifest: String, cursor: String) {
        if cursor == "first" {
            page(reply, manifest: manifest, rows: (0..<50).map { target($0) }, offset: 0, total: 51)
        } else {
            page(reply, manifest: manifest, rows: [target(50)], offset: 50, total: 51)
        }
    }

    private static func target(_ index: Int, project: String = "p") -> [String: Any] {
        let common: [String: Any] = ["task_id": "ticket", "project_id": project, "name": "Recorded \(index).png",
                                    "sha256": Data("file \(index)".utf8).sha256, "recorded_at": "2026-12-02T10:00:00Z"]
        let locator: [String: Any] = index == 0
            ? ["attachment_id": "attachment", "attachment_revision": 1, "object_version": 2, "size": 6,
               "availability": "available", "mode": "managed"]
            : ["recorded_attachment_id": "missing-\(index)", "availability": "not_retained", "availability_label": "file not retained"]
        return common.merging(locator) { current, _ in current }
    }

    private static func page(_ reply: LoopbackHTTPS.Reply, manifest: String, rows: [[String: Any]], offset: Int, total: Int) {
        let cursor: Any = offset + rows.count < total ? "record-50" : NSNull()
        reply.json(["data": ["project_id": "p", "task": ["id": "ticket", "revision": 4], "manifest_id": manifest,
                             "inspection_targets": rows, "inspection_total": total, "inspection_offset": offset,
                             "next_history_cursor": cursor]])
    }
}
