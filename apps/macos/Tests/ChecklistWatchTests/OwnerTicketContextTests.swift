import ChecklistWatchCore
import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistDetailFeatures
@testable import ChecklistOwner
@testable import ChecklistTransport
@testable import ChecklistWorkReview

@MainActor
final class OwnerTicketContextTests: XCTestCase {
    func testTicketRequestHistoryUsesTheExactSavedResponse() async throws {
        let fixture = try WatchFixture { request, reply, _ in TicketContextFixture.requests(request, reply) }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let ticket = TicketContextFixture.ticket
        let query = OwnerTicketContextQuery(ticket: ticket, revision: 4, generation: "1")
        let first = try await query.read(using: fixture.client)
        XCTAssertTrue(first?.rows("human_requests").isEmpty == true)
        XCTAssertEqual(first?.next, "older")
        let second = try await query.read(using: fixture.client, cursor: try XCTUnwrap(first?.next))
        let summaries = try XCTUnwrap(second).rows("human_requests")
        XCTAssertEqual(summaries.count, 1)
        let row = try XCTUnwrap(DetailRequestHistoryRow(try XCTUnwrap(summaries.first), ticket: ticket))
        let request = try await row.reference.read(using: fixture.client)
        let responses = scopedSavedResponses(request, selected: row.savedResponse)
        XCTAssertEqual(row.savedResponse, "saved-first".opaqueID)
        XCTAssertEqual(responses.map { $0["id"].string }, ["saved-first"])
        XCTAssertEqual(responses.first?["continuation_message_id"].string, "first-note")
        XCTAssertTrue(scopedSavedResponses(request, selected: "missing".opaqueID).isEmpty)
        let wrongTicket = DetailRequestReference(summary: summaries[0], ticket: .init("p", "other"))
        XCTAssertNil(wrongTicket)
    }

    func testTicketContextDistinguishesUnavailableFromRefusalAndRejectsStaleEnvelopes() async throws {
        let replies = Record<String>()
        let fixture = try WatchFixture { request, reply, _ in TicketContextFixture.refusals(request, reply, replies: replies) }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let query = OwnerTicketContextQuery(ticket: TicketContextFixture.ticket, revision: 4)
        let missing = try await query.read(using: fixture.client, cursor: "old-route")
        let unimplemented = try await query.read(using: fixture.client, cursor: "unimplemented")
        XCTAssertNil(missing)
        XCTAssertNil(unimplemented)
        for (cursor, issue) in [("denied", WatchIssue.denied), ("wrong-ticket", .changed), ("changed-revision", .changed)] {
            do {
                _ = try await query.read(using: fixture.client, cursor: cursor)
                XCTFail("Expected a scoped refusal or stale projection")
            } catch { XCTAssertEqual(WatchIssue(error), issue) }
        }
        XCTAssertEqual(replies.values, ["old-route", "unimplemented", "denied", "wrong-ticket", "changed-revision"])
    }

    func testAttemptAndCheckpointHistoryRestartsAtTheCurrentTicketRevision() async throws {
        let reads = Record<String>()
        let fixture = try WatchFixture { request, reply, _ in TicketContextFixture.work(request, reply, reads: reads) }
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let ticket = TicketContextFixture.ticket
        var navigation = WatchNavigation()
        navigation.open(.ticket(ticket), source: .search)
        navigation.setPanel(.evidence)
        let entry = try XCTUnwrap(navigation.current)
        let first = try await WatchDetail.read(fixture.client, entry: entry, cursor: nil, generation: "1")
        XCTAssertEqual(first.next, "old")
        XCTAssertEqual(Self.snapshot(first).rows("attempts").first?["id"].string, "attempt")
        XCTAssertEqual(Self.snapshot(first).rows("checkpoints").first?["attempt_id"].string, "attempt-on-another-page")
        let restarted = try await WatchDetail.read(fixture.client, entry: entry, cursor: "old", generation: "1")
        XCTAssertTrue(restarted.reset)
        XCTAssertNil(restarted.next)
        XCTAssertEqual(Self.snapshot(restarted).rows("attempts").map { $0["id"].string }, ["replacement"])
        XCTAssertEqual(reads.values, ["first", "old", "first"])
    }

    func testCurrentVerdictReportOpensOnlyTheExactRetainedVersion() async throws {
        let scenario = TicketReviewFixture()
        let fixture = try WatchFixture(extra: scenario.reply)
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let snapshot = try await scenario.snapshot(fixture.client)
        XCTAssertEqual(snapshot.manifest, "manifest")
        let verdict = try XCTUnwrap(snapshot.rows("reviews").first)
        XCTAssertEqual(verdict["reason"].string, "Reviewed exact submission")
        XCTAssertEqual(snapshot.recordedSubmissions.first?["id"].string, verdict["manifest_id"].string)
        let report = try XCTUnwrap(verdict["evidence_refs"].array.first)
        let kind = WorkArtifactReferences.Kind.reviewReport(verifiedAttempt: true)
        let target = try XCTUnwrap(kind.target(report, ticket: snapshot.ticket))
        XCTAssertTrue(target.isRetained)
        XCTAssertNil(kind.target(report, ticket: .init("q", "ticket")))
        XCTAssertNil(kind.target(.object(report.fields.filter { $0.key != "size" }), ticket: snapshot.ticket))
        XCTAssertNil(WorkArtifactReferences.Kind.reviewReport(verifiedAttempt: false).target(report, ticket: snapshot.ticket))
        let reader = EvidenceReader(client: fixture.client)
        fixture.device.permit(2)
        let file = try await reader.read(target, as: .original)
        defer { file.discard() }
        XCTAssertEqual(try Data(contentsOf: file.url), scenario.report)
        XCTAssertTrue(file.released)
        await assertIssue(.changed, scenario: scenario, fixture: fixture, mode: .reportReplaced) {
            _ = try await reader.read(target, as: .original)
        }
        await assertIssue(.denied, scenario: scenario, fixture: fixture, mode: .reportRefused) {
            _ = try await reader.read(target, as: .original)
        }
        XCTAssertEqual(scenario.versionedReads.values, [3, 3, 3])
        XCTAssertEqual(scenario.transfers.values.count, 1)
    }

    func testSignedFindingWaiverRevalidatesTheExactOpenFinding() async throws {
        let scenario = TicketReviewFixture()
        let fixture = try WatchFixture(extra: scenario.reply)
        defer { fixture.server.close() }
        let stream = try await fixture.start(WatchModel())
        defer { stream.cancel() }
        let snapshot = try await scenario.snapshot(fixture.client)
        let finding = try XCTUnwrap(snapshot.rows("findings").first)
        XCTAssertTrue(snapshot.canWaive(finding))
        let waiver = WorkReviewCommand.waive(.init(finding: finding, reason: " owner reason "))
        let writes = WorkReviewTransactions(read: .init(client: fixture.client, ticket: snapshot.ticket))
        await assertIssue(.stale, scenario: scenario, fixture: fixture, mode: .findingChanged) {
            _ = try await writes.run(waiver, snapshot: snapshot)
        }
        await assertIssue(.denied, scenario: scenario, fixture: fixture, mode: .findingDenied) {
            _ = try await writes.run(waiver, snapshot: snapshot)
        }
        XCTAssertTrue(scenario.waivers.values.isEmpty)
        scenario.mode.add(.normal)
        fixture.device.permit()
        let result = try await writes.run(waiver, snapshot: snapshot)
        guard case .applied = result else { return XCTFail("Expected the signed waiver receipt") }
        XCTAssertEqual(scenario.waivers.values, ["owner reason"])
    }

    private func assertIssue(_ issue: WatchIssue, scenario: TicketReviewFixture, fixture: WatchFixture,
                             mode: TicketReviewFixture.Mode, run: () async throws -> Void) async {
        scenario.mode.add(mode)
        fixture.device.permit(2)
        do { try await run(); XCTFail("Expected refusal") }
        catch { XCTAssertEqual(WatchIssue(error), issue) }
    }

    private static func snapshot(_ detail: WatchDetail) -> WorkReviewSnapshot {
        .init(ticket: TicketContextFixture.ticket, task: detail.primary, context: detail.sections["Work & evidence"] ?? .null, health: .null)
    }
}

private struct TicketReviewFixture: Sendable {
    enum Mode { case normal, reportReplaced, reportRefused, findingChanged, findingDenied }
    let mode = Record<Mode>()
    let report = Data("retained review report".utf8)
    let grant = UUID().uuidString.lowercased()
    let versionedReads = Record<Int>()
    let transfers = Record<Bool>()
    let waivers = Record<String>()

    private var task: [String: Any] {
        TicketContextFixture.task.merging(["current_manifest_id": "manifest"]) { _, new in new }
    }

    private var reportRef: [String: Any] {
        TicketContextFixture.row("report", ["artifact_id": "report", "attachment_revision": 2, "object_version": 3,
            "sha256": report.ownerDigest, "size": report.count, "name": "Report.txt", "mode": "managed", "availability": "available"])
    }

    func snapshot(_ client: ChecklistClient) async throws -> WorkReviewSnapshot {
        let ticket = TicketContextFixture.ticket
        let loaded = try await OwnerTicketContextQuery(ticket: ticket, revision: 4).read(using: client)
        let context = try XCTUnwrap(loaded).value
        return WorkReviewSnapshot(ticket: ticket, task: context["task"], context: context, health: .null)
    }

    func reply(_ request: LoopbackHTTPS.Request, _ response: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch (request.method, request.path) {
        case ("GET", TicketContextFixture.path): response.json(["data": task])
        case ("GET", TicketContextFixture.path + "/context"):
            guard TicketContextFixture.contextCursor(request) != nil else { return false }
            context(response)
        case ("GET", "/checklist-managed/projects/p/report"):
            guard request.headers["authorization"] == nil, request.headers["x-checklist-grant"] == grant,
                  WatchFixture.args(request)["version"] == "3" else { return false }
            transfers.add(true)
            response.send(200, bytes: report, headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/command-admissions"):
            response.json(["command_id": UUID().uuidString.lowercased(), "command_admission": ScriptedService.randomSecret()],
                          headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/commands/attachment_read"), ("POST", "/v1/commands/attachment_read_release"),
             ("POST", "/v1/commands/finding_waive"):
            return command(request, response, service)
        default: return TicketContextFixture.base(request, response)
        }
        return true
    }

    private func context(_ response: LoopbackHTTPS.Reply) {
        if mode.values.last == .findingDenied {
            response.json(404, ["error": ["code": "SCOPE_DENIED"]])
            return
        }
        let review = TicketContextFixture.row("review", ["manifest_id": "manifest", "review_attempt_id": "review-attempt",
            "reason": "Reviewed exact submission", "evidence_refs": [reportRef]])
        let revision = mode.values.last == .findingChanged ? 13 : 12
        let finding = TicketContextFixture.row("finding", ["state": "open", "revision": revision, "manifest_id": "manifest"])
        TicketContextFixture.context(response, task: task, rows: ["reviews": [review], "findings": [finding]])
    }

    private func command(_ request: LoopbackHTTPS.Request, _ response: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        guard let id = request.headers["checklist-command-id"], service.verifiesCommand(request, projectIDInBody: true),
              request.fields["project_id"] as? String == "p" else { return false }
        switch request.path {
        case "/v1/commands/finding_waive":
            guard request.fields["finding_id"] as? String == "finding", request.fields["expected_revision"] as? Int == 12,
                  let reason = request.fields["reason"] as? String else { return false }
            waivers.add(reason)
            success(response, id: id, data: ["finding_id": "finding", "disposition": "waived"])
        case "/v1/commands/attachment_read_release":
            guard let hold = request.fields["read_hold_id"] as? String else { return false }
            success(response, id: id, data: ["read_hold_id": hold])
        default:
            guard request.fields["attachment_id"] as? String == "report", request.fields["representation"] as? String == "original",
                  let version = request.fields["object_version"] as? Int, version == 3 else { return false }
            versionedReads.add(version)
            if mode.values.last == .reportRefused {
                response.json(403, ["command_id": id, "command_outcome": "rejected", "error": ["code": "SCOPE_DENIED"]])
            } else { success(response, id: id, data: lease(service)) }
        }
        return true
    }

    private func lease(_ service: ScriptedService) -> [String: Any] {
        let expiry = ISO8601DateFormatter().string(from: Date().addingTimeInterval(30))
        let version = mode.values.last == .reportReplaced ? 4 : 3
        return reportRef.merging([
            "object_version": version, "object_id": UUID().uuidString.lowercased(), "unlinked": false,
            "representation": "original", "offset": 0, "length": report.count, "next_offset": report.count,
            "eof": true, "chunk_sha256": report.ownerDigest, "read_hold_id": UUID().uuidString.lowercased(),
            "read_hold_expires_at": expiry, "revision": 9,
            "transfer": ["url": service.origin.description + "/checklist-managed/projects/p/report?version=3",
                         "headers": ["x-checklist-grant": grant], "expires_at": expiry],
        ]) { _, new in new }
    }

    private func success(_ response: LoopbackHTTPS.Reply, id: String, data: [String: Any]) {
        response.json(["command_id": id, "command_outcome": "succeeded", "data": data], headers: ["Cache-Control": "no-store"])
    }
}

private enum TicketContextFixture {
    static let ticket = WatchID("p", "ticket")
    static let path = "/v1/projects/p/tickets/ticket"

    static func requests(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        switch request.path {
        case path + "/context":
            guard let cursor = contextCursor(request) else { return false }
            if cursor == "first" {
                context(reply, rows: ["human_requests": [row("foreign", ["task_id": "other"])]], next: "older")
            } else if cursor == "older" {
                context(reply, rows: ["human_requests": [row("request", ["latest_response_id": "saved-first"])]])
            } else { return false }
        case "/v1/projects/p/requests/request":
            reply.json(["data": row("request", ["responses": [
                ["id": "saved-first", "origin": "human_ui", "continuation_message_id": "first-note"],
                ["id": "saved-current", "origin": "human_ui", "continuation_message_id": "current-note"],
            ]])])
        default: return base(request, reply)
        }
        return true
    }

    static func refusals(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, replies: Record<String>) -> Bool {
        guard request.path == path + "/context" else { return base(request, reply) }
        guard let cursor = contextCursor(request) else { return false }
        replies.add(cursor)
        switch cursor {
        case "old-route": reply.send(404)
        case "unimplemented": reply.send(501)
        case "denied": reply.json(404, ["error": ["code": "SCOPE_DENIED"]])
        case "wrong-ticket": context(reply, task: WatchFixture.record("other", "p", "active"))
        case "changed-revision": context(reply, task: task.merging(["revision": 5]) { _, new in new })
        default: return false
        }
        return true
    }

    static func work(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, reads: Record<String>) -> Bool {
        guard request.path == path + "/context" else { return base(request, reply) }
        guard let cursor = contextCursor(request) else { return false }
        reads.add(cursor)
        if cursor == "old" { reply.json(409, ["error": ["code": "CURSOR_RESET"]]) }
        else if reads.values.count == 1 {
            context(reply, rows: ["attempts": [row("attempt"), row("foreign-attempt", ["project_id": "q"])],
                                  "checkpoints": [row("checkpoint", ["attempt_id": "attempt-on-another-page"])]], next: "old")
        } else { context(reply, rows: ["attempts": [row("replacement")]]) }
        return true
    }

    static var task: [String: Any] { WatchFixture.record(ticket.id, ticket.project, "active") }

    static func row(_ id: String, _ fields: [String: Any] = [:]) -> [String: Any] {
        ["id": id, "task_id": ticket.id, "project_id": ticket.project].merging(fields) { _, new in new }
    }

    static func context(_ reply: LoopbackHTTPS.Reply, task: [String: Any] = TicketContextFixture.task,
                        rows: [String: [[String: Any]]] = [:], next: String? = nil) {
        reply.json(["data": ["project_id": ticket.project, "task": task, "collections": rows, "has_more_records": next != nil,
                             "next_history_cursor": next as Any? ?? NSNull()]])
    }

    static func contextCursor(_ request: LoopbackHTTPS.Request) -> String? {
        let args = WatchFixture.args(request)
        guard request.method == "GET", request.headers["authorization"] != nil,
              args["detail_level"] == "full", args["expected_revision"] == "4" else { return nil }
        return args["history_cursor"] ?? "first"
    }

    static func base(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects"): WatchFixture.projects(reply)
        case ("GET", "/v1/tickets"): reply.json(WatchFixture.page(tasks: []))
        case ("GET", path): reply.json(["data": task])
        case ("GET", path + "/health"): reply.json(["data": ["state": "active"]])
        default: return false
        }
        return true
    }
}
