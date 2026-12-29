@testable import ChecklistNeedsYou
@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

final class OwnerRequestProjectionTests: XCTestCase, @unchecked Sendable {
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
