import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTransport
@testable import ChecklistTestFixtures

@MainActor
final class AnswerCapacityTests: XCTestCase {
    func testOneByteOfJournalRoomAndOneExtraDraft() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let key = DraftScope(projectID: "p", form: "request:test")
            let content = Data(repeating: 0xFF, count: 33)
            let cost = try JSONEncoder().encode(Journal.Draft(target: key, content: content)).count
            let limit = 512 * 1024
            for offset in [-1, 0, 1] {
                let meter = DraftCapacity.record(Journal(), scope: scope, bytes: limit - cost + offset)
                XCTAssertEqual(meter.fits(content, at: key), offset <= 0)
            }
            var journal = Journal()
            for index in 0...32 {
                let target = DraftScope(projectID: "p", form: "request:\(index)")
                let meter = DraftCapacity.record(journal, scope: scope, bytes: 2500)
                XCTAssertEqual(meter.fits(content, at: target), index < 32)
                if index == 32 { XCTAssertTrue(meter.fits(content, at: journal.drafts[0].target)) }
                journal.drafts.append(.init(target: target, content: content))
            }
        }
    }

    func testSixteenPendingCommandsStopNextBeforeAdmission() async throws {
        try await withDesk { desk, fixture, scope in
            _ = desk.edit("notes", .string("keep this"), from: NativeDraftSource().next(), seen: 0)
            try await desk.flush()
            let plan = try desk.plan(.partial)
            var journal = try await fixture.client.journal(scope)
            for _ in 1...16 {
                let admission = Admission(command_id: UUID().uuidString, command_admission: nil)
                journal.commands.append(.init(admission: admission, intent: plan.action.intent))
            }
            try await fixture.client.save(journal, scope: scope)
            let before = fixture.device.signaturesProduced
            let permit = try desk.reserve(plan)
            do { _ = try await desk.send(plan, permit: permit); XCTFail("A full journal cannot admit a new command") }
            catch { XCTAssertEqual(error as? ClientError, .journalFull) }
            XCTAssertEqual(fixture.device.signaturesProduced, before)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            XCTAssertEqual(desk.draft.text["notes".opaqueID], "keep this")
        }
    }

    func testSavedListAndRemovalAreVersionBound() async throws {
        try await withDesk { desk, _, _ in
            let writer = NativeDraftSource()
            _ = desk.edit("notes", .string("one"), from: writer.next(), seen: 0)
            try await desk.flush()
            let drafts = await RequestDesk.drafts(desk.client)
            XCTAssertEqual(drafts, [desk.target])
            let first = await desk.savedAnswers()
            XCTAssertEqual(first.first?.draft.plainText, "one")
            _ = desk.edit("notes", .string("second"), from: writer.next(), seen: 1)
            try await desk.flush()
            do { try await desk.removeSaved(XCTUnwrap(first.first)); XCTFail("Stale delete") }
            catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            let fresh = await desk.savedAnswers()
            XCTAssertEqual(fresh.first?.draft.plainText, "second")
            try await desk.removeSaved(XCTUnwrap(fresh.first))
            let now = await desk.savedAnswers()
            XCTAssertTrue(now.isEmpty)
            XCTAssertTrue(desk.draft.isEmpty)
        }
    }

    private func withDesk(_ operation: (RequestDesk, OwnerFixture, InstallationScope) async throws -> Void) async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let form = try request()
            let desk = RequestDesk.of(fixture.client, RequestTarget(form.entry))
            try await desk.install(form, for: scope)
            try await operation(desk, fixture, scope)
        }
    }

    private func request() throws -> OwnerRequest {
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        return try OwnerRequest(entry: entry, request: wire(requestRow(withReview: false)), review: .null)
    }
}
