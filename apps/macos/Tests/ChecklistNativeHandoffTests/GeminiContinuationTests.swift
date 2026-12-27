import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistNativeHandoff

final class GeminiContinuationTests: XCTestCase {
    private let ticket = WatchID("project-g", "ticket-g")

    func testGeminiProviderTitleBundleAndInstructionSupport() async throws {
        XCTAssertEqual(ContinuationProvider.gemini.rawValue, "gemini")
        XCTAssertEqual(ContinuationProvider.gemini.title, "Gemini")
        XCTAssertNil(ContinuationProvider.gemini.bundleID)
        XCTAssertEqual(ContinuationProvider.allCases, [.codex, .claude, .gemini])

        let record: WatchValue = .object([
            "project_id": .string(ticket.project), "id": .string(ticket.id), "revision": .integer(3),
            "key": .string("GEM-7"), "status_category": .string("active"), "archived": .boolean(false),
        ])
        let target = try XCTUnwrap(NativeTicketTarget(id: ticket, record: record))
        let instruction = try target.instruction(origin: ServerOrigin("https://checklist.example"))
        XCTAssertTrue(instruction.contains("GEM-7"))
        XCTAssertTrue(instruction.contains(#"{"project_id":"project-g","task_id":"ticket-g"}"#))

        // Attempting to open a desktop bundle for Gemini throws appUnavailable rather than crashing.
        do {
            try await NativeApplication.open(.gemini)
            XCTFail("Expected Gemini without desktop bundle ID to report appUnavailable")
        } catch let issue as NativeApplication.Issue {
            XCTAssertTrue(issue.localizedDescription.contains("Gemini"))
        }
    }

    func testConversationAddressAcceptsGeminiWorkerSession() throws {
        let sessionRecord: WatchValue = .object([
            "id": .string("sess-gem-1"),
            "project_id": .string(ticket.project),
            "provider": .string("gemini"),
            "role": .string("worker"),
            "installation": .string("inst-1"),
            "state": .string("connected"),
            "owner_revoked": .boolean(false),
            "authorization_generation": .string("2"),
            "revision": .integer(4),
        ])
        let address = try XCTUnwrap(ConversationAddress(ticket: ticket, record: sessionRecord))
        XCTAssertEqual(address.session.rawValue, "sess-gem-1")
        let access = try XCTUnwrap(ConversationAccess(ticket: ticket, record: sessionRecord))
        XCTAssertEqual(access.operation, .disconnect)
    }
}
