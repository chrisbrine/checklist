@testable import ChecklistNeedsYou
@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

final class OwnerRequestProjectionTests: XCTestCase, @unchecked Sendable {
    func testSavedResponseDeliveryUsesExactRetainedLinkAndFencesCacheAndScope() async throws {
        let phase = Record<String>()
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects/p/requests/request-1": Self.replyRequest(reply)
            case "/v1/projects/p/messages/pinned-note/deliveries":
                guard request.query == "task_id=t" else { return false }
                Self.replyDelivery(reply, headers: request.headers, phase: phase.values.last)
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
            let request = try await OwnerRequest.read(fixture.client, entry: entry)
            let source = try await MainActor.run {
                let history = OwnerResponseHistory(request: request)
                let responses = request.record["responses"].array
                XCTAssertNil(history.deliverySource(for: responses[1]))
                return try XCTUnwrap(history.deliverySource(for: responses[0]))
            }
            let namespace = UUID().uuidString
            let initial = try await source.read(using: fixture.client, namespace: namespace)
            let cached = try await source.read(using: fixture.client, namespace: namespace)
            XCTAssertEqual(initial, ["recipient · Queued"])
            XCTAssertEqual(cached, initial)
            let path = "/v1/projects/p/messages/pinned-note/deliveries"
            XCTAssertEqual(fixture.requests(path).last?.headers["if-none-match"], Self.tag)
            phase.add("stale")
            do {
                _ = try await source.read(using: fixture.client, namespace: namespace)
                XCTFail("A different message must not supply this response’s delivery")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            phase.add("missing")
            let empty = try await source.read(using: fixture.client, namespace: namespace)
            XCTAssertEqual(empty, [])
            phase.add("denied")
            do {
                _ = try await source.read(using: fixture.client, namespace: namespace)
                XCTFail("Scope refusal must remain visible")
            } catch { XCTAssertEqual(error as? ClientError, .refused(status: 403, code: "SCOPE_DENIED")) }
            XCTAssertEqual(fixture.requests(path).count, 5)
            XCTAssertTrue(fixture.requests("/v1/projects/p/messages/inexact-latest/deliveries").isEmpty)
        }
    }

    func testOptedInFileExplanationUsesSignedAnswerAndChangedFormRefusesSubmission() async throws {
        let forms = Record<Int>()
        forms.add(7)
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/projects/p/requests/request-1":
                let form = forms.values.last ?? 7
                var row = requestRow(revision: form + 4, form: form, withReview: false)
                row["file_requests"] = Self.fileQuestions(optedIn: form == 7)
                OwnerFixture.respond(reply, data: row)
            case "/v1/commands/human_request_answer":
                let files = request.fields["files"] as? [[String: Any]] ?? []
                OwnerFixture.accept(request, using: service, reply, data: ["state": "pending"],
                                    allowed: request.fields["explanation"] as? String == "General notes" &&
                                        files.first?["explanation"] as? String == "Compare the fixture" &&
                                        files.last?["explanation"] == nil)
            default: return false
            }
            return true
        }
        try await fixture.withSession { scope in
            let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
            let request = try await OwnerRequest.read(fixture.client, entry: entry)
            var draft = Self.fileDraft()
            let action = try request.action(.partial, draft: draft, inspected: [], client: fixture.client)
            fixture.device.permit()
            let result = try await action.send(using: fixture.client, scope: scope)
            guard case .committed = result else { return XCTFail("Expected admitted file explanation") }
            draft.fileNotes["support".opaqueID] = String(repeating: "é", count: 8_001)
            XCTAssertThrowsError(try request.action(.partial, draft: draft, inspected: [], client: fixture.client))
            forms.add(8)
            fixture.device.permit()
            do {
                _ = try await action.send(using: fixture.client, scope: scope)
                XCTFail("Changed form must require reconsideration before writing")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            XCTAssertEqual(fixture.requests("/v1/commands/human_request_answer").count, 1)
        }
    }

    private static let tag = "\"1-\(fixtureDigest)\""

    private static func replyRequest(_ reply: LoopbackHTTPS.Reply) {
        var row = requestRow(withReview: false)
        row["responses"] = [
            ["id": "saved-old", "origin": "human_ui", "form_revision": 6, "continuation_message_id": "pinned-note"],
            ["id": "saved-new", "origin": "human_ui", "form_revision": 7, "continuation_message_id": NSNull()],
        ]
        row["continuation_message_id"] = "inexact-latest"
        OwnerFixture.respond(reply, data: row)
    }

    private static func replyDelivery(_ reply: LoopbackHTTPS.Reply, headers: [String: String], phase: String?) {
        switch phase {
        case "denied": reply.json(403, ["error": ["code": "SCOPE_DENIED"]])
        case "missing": reply.json(501, [:])
        case "stale": OwnerFixture.respond(reply, data: ["message_id": "another", "task_id": "t", "deliveries": []])
        default:
            if headers["if-none-match"] == tag { reply.send(304, headers: ["ETag": tag]); return }
            reply.json(["data": ["message_id": "pinned-note", "task_id": "t", "deliveries": [
                ["id": "receipt", "message_id": "pinned-note", "project_id": "p", "recipient_session_id": "recipient", "state": "queued"],
            ]]], headers: ["ETag": tag])
        }
    }

    private static func fileQuestions(optedIn: Bool) -> [[String: Any]] {
        [["id": "support", "kind": "file", "prompt": "Supporting file", "optional_explanation": optedIn],
         ["id": "other", "kind": "file", "prompt": "Second file"]]
    }

    private static func fileDraft() -> RequestDraft {
        let first = AnswerFile(objectID: "support-object", objectVersion: 2, sha256: fixtureDigest, name: "fixture.png")
        let second = AnswerFile(objectID: "other-object", objectVersion: 3, sha256: fixtureDigest, name: "other.png")
        return RequestDraft(files: ["support".opaqueID: [first], "other".opaqueID: [second]],
                            fileNotes: ["support".opaqueID: " Compare the fixture ", "other".opaqueID: "Do not send this"],
                            explanation: "General notes")
    }
}
