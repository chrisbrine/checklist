@testable import ChecklistNeedsYou
@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

@MainActor
final class OwnerRestoreTests: XCTestCase {
    func testYourTicketsReadsHumanSummaryPagesWithIndependentCount() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/tickets" else { return false }
            let next = request.query?.contains("cursor=two") == true
            OwnerFixture.respond(reply, data: [
                "schema_version": 1,
                "tickets_page": ["human_task_count": 31, "next_cursor": next ? NSNull() : "two",
                                 "has_more": !next, "tasks": [["project_id": "p", "id": next ? "t2" : "t1",
                                                               "key": next ? "PX-2" : "PX-1", "title": "Owner work"]]],
            ])
            return true
        }
        try await fixture.withSession { _ in
            let page = try await OwnerTicketPage.read(fixture.client, cursor: nil)
            let tail = try await OwnerTicketPage.read(fixture.client, cursor: page.next)
            XCTAssertEqual(page.count, 31)
            XCTAssertEqual(page.rows.map(\.id), [WatchID("p", "t1")])
            XCTAssertEqual(tail.rows.map(\.id), [WatchID("p", "t2")])
            XCTAssertNil(tail.next)
            try assertHumanFilter(fixture.requests("/v1/tickets"))
        }
    }

    func testNeedsYouLinkReadsExactProjectKindAndItem() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/workspace" else { return false }
            let items = URLComponents(string: "https://localhost/?" + (request.query ?? ""))?.queryItems ?? []
            let fields = Dictionary(uniqueKeysWithValues: items.map { ($0.name, $0.value ?? "") })
            let wanted = fields["owner_inbox_id"] == "chosen" && fields["owner_inbox_kind"] == "request" &&
                fields["owner_inbox_project_id"] == "p" && fields["owner_inbox_status"] == "open" &&
                fields["surface"] == "requests"
            let row = fixtureEntry("request", wanted ? "chosen" : "different")
            OwnerFixture.respond(reply, data: ["owner_inbox": ["rows": [row]]])
            return true
        }
        try await fixture.withSession { _ in
            let target = try XCTUnwrap(OwnerInboxTarget(project: "p", kind: "request", id: "chosen"))
            let selected = try await OwnerInboxPage.exact(fixture.client, id: target.id, status: .open, namespace: "test-window")
            XCTAssertEqual(selected.id, target.id)
            let mismatch = try XCTUnwrap(OwnerInboxTarget(project: "other", kind: "request", id: "chosen"))
            do {
                _ = try await OwnerInboxPage.exact(fixture.client, id: mismatch.id, status: .open)
                XCTFail("The other project should not select a Needs You row.")
            } catch let issue as WatchIssue {
                XCTAssertEqual(issue, .changed)
            }
        }
    }

    private func assertHumanFilter(_ requests: [LoopbackHTTPS.Request]) throws {
        XCTAssertEqual(requests.count, 2)
        for request in requests {
            let token = try XCTUnwrap(request.query?.split(separator: "&").first { $0.hasPrefix("filter=") })
                .dropFirst("filter=".count)
            let encoded = token.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
            let padded = encoded.padding(toLength: (encoded.count + 3) / 4 * 4, withPad: "=", startingAt: 0)
            let data = try XCTUnwrap(Data(base64Encoded: padded))
            let decoded = try JSONDecoder().decode(WatchValue.self, from: data)
            XCTAssertEqual(decoded["view"]["surface"].string, "tickets")
            let expected = #"{"view":{"group_by":"status","order_by":"manual","planned_assignee":"human","status_filter":"all","surface":"tickets","tag_filter":"all"}}"#
            XCTAssertEqual(String(decoding: data, as: UTF8.self), expected)
            XCTAssertEqual(decoded["view"]["planned_assignee"].string, "human")
        }
    }

    func testSavedResponseUsesExactHistoricalFormAndContinuation() throws {
        var data = requestRow(withReview: false)
        let old: [String: Any] = ["id": "response-old", "origin": "human_ui", "form_revision": 6,
                                  "form_identity": "form-6", "continuation_message_id": "message-old"]
        let latest = ["id": "response-current", "origin": "human_ui", "form_revision": 7, "form_identity": "form-7"]
            as [String: Any]
        data["responses"] = [old, latest]
        data["continuation_message_id"] = "message-current"
        data["form_history"] = [["form_revision": 6, "form_identity": "form-6", "questions": [
            ["id": "choice", "prompt": "Original question", "type": "choice",
             "options": [["id": "one", "label": "Original label"]]],
        ]]]
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        let request = try OwnerRequest(entry: entry, request: wire(data), review: .null)
        let history = OwnerResponseHistory(request: request)
        let answer = try wire(["question_id": "choice", "option_ids": ["one"]])
        XCTAssertEqual(history.question(for: answer, in: try wire(old))?.options.first?.title, "Original label")
        XCTAssertEqual(history.question(for: answer, in: try wire(["form_revision": 6]))?.options.first?.title,
                       "Original label")
        XCTAssertEqual(history.deliverySource(for: try wire(old))?.message, "message-old".opaqueID)
        XCTAssertNil(history.deliverySource(for: try wire(latest)))
        var forged = old
        forged["form_identity"] = "form-7"
        XCTAssertNil(history.deliverySource(for: try wire(forged)))
    }

    func testQuestionWithoutExplicitTypeUsesTextDefault() throws {
        let question = try RequestQuestion(wire(["id": "notes", "prompt": "Read the result"]))
        XCTAssertEqual(question.type, "text")
    }

    func testCancelCarriesReasonOnExactRequest() throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        let request = try OwnerRequest(entry: entry, request: wire(requestRow(withReview: false)), review: .null)
        let draft = RequestDraft(explanation: "  This check was replaced.  ")
        let action = try request.action(.cancel, draft: draft, inspected: [], client: fixture.client)
        let fields = try JSONDecoder().decode(WatchValue.self, from: action.intent.arguments)
        XCTAssertEqual(fields["reason"].string, "This check was replaced.")
        XCTAssertEqual(fields["request_id"].string, "request-1")
        XCTAssertEqual(fields["expected_revision"].integer, 11)
    }

    func testSavedDeliveryDistinguishesQueueAndAcknowledgment() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/projects/p/messages/note/deliveries", request.query == "task_id=t" else { return false }
            OwnerFixture.respond(reply, data: ["message_id": "note", "task_id": "t", "deliveries": [
                ["id": "d1", "message_id": "note", "project_id": "p", "recipient_session_id": "first", "state": "queued"],
                ["id": "d2", "message_id": "note", "project_id": "p", "recipient_session_id": "next", "state": "acknowledged"],
            ]])
            return true
        }
        try await fixture.withSession { _ in
            let source = OwnerResponseDelivery.Source(ticket: WatchID("p", "t"), message: "note".opaqueID)
            let labels = try await source.read(using: fixture.client)
            XCTAssertEqual(labels, ["first · Queued", "next · Acknowledged"])
        }
    }

    func testPartialAnswerPreservesAttachmentNoteWithoutForgingObjectFields() throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        var data = requestRow(withReview: false)
        data["file_requests"] = [["id": "support", "kind": "file", "prompt": "Supporting file",
                                  "optional_explanation": true]]
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        let request = try OwnerRequest(entry: entry, request: wire(data), review: .null)
        var draft = RequestDraft()
        draft.fileNotes["support".opaqueID] = "Synthetic attachment context"
        draft.files["support".opaqueID] = [.init(objectID: "file", objectVersion: 2, sha256: fixtureDigest, name: "proof.png")]
        let restored = try JSONDecoder().decode(RequestDraft.self, from: JSONEncoder().encode(draft))
        let action = try request.action(.partial, draft: restored, inspected: [], client: fixture.client)
        let fields = try JSONDecoder().decode(WatchValue.self, from: action.intent.arguments)
        XCTAssertEqual(fields["explanation"].string, "")
        XCTAssertEqual(fields["files"].array.first?["explanation"].string, "Synthetic attachment context")
        XCTAssertEqual(fields["files"].array.first?.fields.keys.sorted(), ["explanation", "file_request_id", "object_refs"])
        XCTAssertEqual(fields["files"].array.first?["object_refs"].array.first?["object_version"].integer, 2)
    }

    func testComparisonKeepsPreviousEvidenceOutsideApprovalTarget() throws {
        var data = requestRow(withReview: false)
        data["previous_inspection_targets"] = [
            ["project_id": "p", "task_id": "t", "attachment_id": "old", "attachment_revision": 4,
             "object_version": 2, "name": "Previous", "sha256": fixtureDigest, "size": 40,
             "mode": "managed", "availability": "available"],
            ["project_id": "p", "task_id": "t", "recorded_attachment_id": "missing", "name": "Earlier image",
             "recorded_at": "2026-12-02T11:00:00Z", "sha256": fixtureDigest, "availability": "not_retained"],
            ["project_id": "foreign", "task_id": "t", "attachment_id": "other", "attachment_revision": 5,
             "object_version": 4, "name": "Foreign", "sha256": fixtureDigest, "size": 40,
             "mode": "managed", "availability": "available"],
        ]
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        let request = try OwnerRequest(entry: entry, request: wire(data), review: .null)
        XCTAssertTrue(request.evidence.isEmpty)
        XCTAssertEqual(request.previousEvidence.map(\.name), ["Previous"])
        XCTAssertEqual(request.previousEvidence.first?.retained?.version, 2)
        XCTAssertEqual(request.previousEvidence.first?.retained?.sha256, fixtureDigest)
        XCTAssertEqual(request.unretainedEvidence.map { $0["name"].string }, ["Earlier image"])
        XCTAssertEqual(request.unretainedEvidence.first?["recorded_at"].string, "2026-12-02T11:00:00Z")
        XCTAssertEqual(request.unretainedEvidence.first?["sha256"].string, fixtureDigest)
    }

    func testLargeEvidenceUsesExactGrantedSizeWithoutClientCap() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let transfer: WatchValue = .object(["url": .string("https://fixture.local/object"),
                                                "expires_at": .string("2097-01-01T00:00:00Z")])
            let size: Int64 = 70 * 1024 * 1024
            let grant = try EvidenceReader.transferGrant(transfer, project: "p", scope: scope, bytes: size,
                                                         digest: fixtureDigest)
            XCTAssertEqual(grant.bytes, size)
        }
    }
}
