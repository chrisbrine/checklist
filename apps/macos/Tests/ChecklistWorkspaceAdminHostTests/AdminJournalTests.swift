import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistWorkspaceAdminHost

private struct SampleJournalState: Codable, Equatable, Sendable {
    let action: String
    let revision: Int
}

private enum SampleRawEffect: String, Equatable, Sendable {
    case publish, archive
}

@MainActor
final class AdminJournalTests: XCTestCase {
    func testCompareAndSwapDraftMatchesExactBytesAndDigestWithoutClobbering() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let target = DraftScope(projectID: "p", form: "admin-journal-test:v1")
            let journal = AdminJournal<SampleJournalState>(client: fixture.client, scope: target)
            let initial = Data("first".utf8)
            let updated = Data("second".utf8)

            try await journal.replaceDraft(initial, matching: nil, in: scope)
            let readInitial = try await journal.readDraft(in: scope)
            XCTAssertEqual(readInitial, initial)

            do {
                try await journal.replaceDraft(updated, matching: nil, in: scope)
                XCTFail("Expected stale error when baseline bytes differ")
            } catch ClientError.stale {}

            let wrongDigest = try await journal.replaceDraft(updated, matchingDigest: updated.ownerDigest, in: scope)
            XCTAssertFalse(wrongDigest)
            let afterWrong = try await journal.readDraft(in: scope)
            XCTAssertEqual(afterWrong, initial)

            let replaced = try await journal.replaceDraft(updated, matchingDigest: initial.ownerDigest, in: scope)
            XCTAssertTrue(replaced)
            let afterReplaced = try await journal.readDraft(in: scope)
            XCTAssertEqual(afterReplaced, updated)

            let otherScope = InstallationScope(
                origin: scope.origin, serverID: scope.serverID, incarnation: "other",
                authorityEpoch: scope.authorityEpoch, issuer: scope.issuer,
                issuerGeneration: scope.issuerGeneration
            )
            do {
                _ = try await journal.replaceDraft(nil, matchingDigest: updated.ownerDigest, in: otherScope)
                XCTFail("Expected stale error on installation scope drift")
            } catch ClientError.stale {}
        }
    }

    func testFeatureCodecsEncodeJsonRawAndRawDataIdentically() throws {
        let target = DraftScope(projectID: "p", form: "admin-codec-test:v1")
        let fixture = try OwnerFixture { _, _, _ in false }
        let jsonJournal = AdminJournal<SampleJournalState>(client: fixture.client, scope: target)
        let encoded = try jsonJournal.feature(.init(action: "save", revision: 3))
        let decoded = try JSONDecoder().decode(SampleJournalState.self, from: XCTUnwrap(encoded.content))
        XCTAssertEqual(decoded, .init(action: "save", revision: 3))

        let rawJournal = AdminJournal<SampleRawEffect>(raw: fixture.client, scope: target)
        let rawFeature = try rawJournal.feature(.publish)
        XCTAssertEqual(rawFeature.content, Data("publish".utf8))

        let bytesJournal = AdminJournal<Data>(bytes: fixture.client, scope: target)
        let payload = Data([1, 2, 3])
        XCTAssertEqual(try bytesJournal.feature(payload).content, payload)
    }

    func testValidDraftChecksExactKeysAndUTF8Limits() {
        let drafts = ["edit": ["title": 5, "note": 10]]
        XCTAssertTrue(AdminFields.validDraft("edit", values: ["title": "hello", "note": "world"], in: drafts))
        XCTAssertFalse(AdminFields.validDraft("edit", values: ["title": "too long", "note": "ok"], in: drafts))
        XCTAssertFalse(AdminFields.validDraft("edit", values: ["title": "ok"], in: drafts))
        XCTAssertFalse(AdminFields.validDraft("missing", values: ["title": "ok"], in: drafts))
    }
}
