import AppKit
import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTransport
@testable import ChecklistTestFixtures
@testable import ChecklistTrustedControls

@MainActor
final class AnswerProtectionTests: XCTestCase {
    private let size = CGSize(width: 240, height: 180)
    private let target = RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID)

    func testFreshDownAt399And400AndUseAt500And501() {
        for ms in [399, 400, 401] {
            for age in [499, 500, 501] {
                var input = StripInput()
                input.presented(at: 0, held: false)
                let down = StripInput.Press(source: .key(36), control: "send", onset: Double(ms) / 1000)
                XCTAssertEqual(input.begin(down, trusted: true, focused: true, single: true), ms >= 400)
                let used = input.consume(.key(36), control: "send", now: down.onset + Double(age) / 1000)
                XCTAssertEqual(used, ms >= 400 && age <= 500)
                XCTAssertFalse(input.consume(.key(36), control: "send", now: down.onset + 0.5))
            }
        }
    }

    func testHeldRepeatClickFocusAndWrongControl() {
        var input = StripInput()
        let press = StripInput.Press(source: .key(36), control: "1", onset: 2)
        input.reset(held: true)
        input.presented(at: 0, held: true)
        XCTAssertFalse(input.begin(press, trusted: true, focused: true, single: true))
        input.presented(at: 1, held: false)
        XCTAssertFalse(input.begin(press, trusted: false, focused: true, single: true))
        XCTAssertFalse(input.begin(press, trusted: true, focused: false, single: true))
        XCTAssertFalse(input.begin(press, trusted: true, focused: true, single: false))
        XCTAssertTrue(input.begin(press, trusted: true, focused: true, single: true))
        XCTAssertFalse(input.consume(.key(36), control: "2", now: 2))
        var clicks = ClickHistory()
        XCTAssertTrue(clicks.single(at: .zero, time: 1, count: 1, interval: 0.6))
        XCTAssertFalse(clicks.single(at: .zero, time: 1.45, count: 1, interval: 0.6))
        XCTAssertFalse(clicks.single(at: .zero, time: 2.4, count: 2, interval: 0.6))
    }

    func testOneContinuousSecondAfterDrawAndExplicitPlay() {
        for kind in [LookWitness.Kind.image, .pdf, .text, .video, .quickLook] {
            var proof = LookWitness(kind)
            for n in 0...22 { XCTAssertFalse(proof.sample(Double(n) / 20, clear: true, size: size)) }
            proof.drawn = true
            if kind == .video {
                for n in 0...24 { XCTAssertFalse(proof.sample(Double(n) / 20, clear: true, size: size)) }
                proof.played = true
            }
            for n in 0...19 { XCTAssertFalse(proof.sample(2 + Double(n) / 20, clear: true, size: size)) }
            XCTAssertFalse(proof.sample(2.999, clear: true, size: size))
            XCTAssertTrue(proof.sample(3, clear: true, size: size))
            XCTAssertFalse(proof.sample(3.01, clear: false, size: size))
            XCTAssertFalse(proof.sample(3.02, clear: true, size: size))
            XCTAssertFalse(proof.sample(4.2, clear: true, size: size))
        }
    }

    func testTinyViewerAndInterruptionAt900ms() {
        var proof = LookWitness(.image)
        proof.drawn = true
        for n in 0...30 {
            let point = Double(n) / 20
            let area = n == 18 ? CGSize(width: 239, height: 180) : size
            XCTAssertFalse(proof.sample(point, clear: true, size: area))
        }
    }

    func testRefusalsDoNotEchoProofMaterialOrCommandIDs() {
        let marker = "test-only-private-canary"
        let errors: [ClientError] = [.ownerProofRefused(marker), .refused(status: 403, code: marker), .outcomeUnknown(marker)]
        for error in errors { XCTAssertFalse(answerIssue(error).contains(marker)) }
    }

    func testUnsafeOptionTextAndBidiNeverLookLikeACommand() {
        XCTAssertEqual("\u{202E}Cancel request\u{2069}".quotedOption, "“Cancel request”")
        XCTAssertEqual("<a href='secret'>".quotedOption, "“<a href='secret'>”")
    }

    func testDeskRefusesSubstitutionHeldEditAndDuplicateReservation() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let desk = RequestDesk.of(fixture.client, target)
            let form = try self.form()
            try await desk.install(form, for: scope)
            let writer = NativeDraftSource()
            _ = desk.edit("notes", .string("before"), from: writer.next(), seen: 0)
            let plan = try desk.plan(.partial)
            let permit = try desk.reserve(plan)
            XCTAssertThrowsError(try desk.reserve(plan))
            _ = desk.edit("notes", .string("after"), from: writer.next(), seen: 1)
            XCTAssertThrowsError(try permit.check(scope))
            let calls = fixture.device.signaturesProduced
            do { _ = try await desk.send(plan, permit: permit); XCTFail("Edit must invalidate") }
            catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            XCTAssertEqual(fixture.device.signaturesProduced, calls)
            XCTAssertTrue(fixture.requests("/v1/commands/human_request_answer").isEmpty)
            XCTAssertEqual(desk.draft.text["notes".opaqueID], "after")
            XCTAssertThrowsError(try desk.reserve(plan))
            let prior = desk.presentation
            try await desk.install(self.form(8), for: scope)
            XCTAssertNotEqual(desk.presentation, prior)
            XCTAssertTrue(desk.changed)
            XCTAssertThrowsError(try desk.plan(.snooze))
            try await desk.accept(XCTUnwrap(desk.replacement))
            XCTAssertEqual(desk.draft.text["notes".opaqueID], "after")
            try await desk.flush()
            desk.revoke()
            XCTAssertTrue(desk.projection.fields.isEmpty)
        }
    }

    func testEveryFreshReadFenceFieldRefusesItsOwnMutation() async throws {
        let changes = Record<String>()
        let fixture = try OwnerFixture { request, reply, _ in
            let key = changes.values.last ?? ""
            if request.path.hasSuffix("/requests/request-1") {
                OwnerFixture.respond(reply, data: Self.request(key))
            } else if request.path.hasSuffix("/review-requests/review-1/context") {
                OwnerFixture.respond(reply, data: Self.review(key))
            } else { return false }
            return true
        }
        try await fixture.withSession { _ in
            let request = try await target.read(fixture.client)
            let action = try request.action(.snooze, draft: .init(), inspected: [], client: fixture.client)
            try await action.verify()
            let keys = ["id", "project_id", "task_id", "revision", "form_revision", "form_identity", "title",
                        "review_request_id", "target_manifest_id", "target_attachment_id", "target_sha256",
                        "task", "review_request", "target_manifest", "direction_cursor", "attachment_id",
                        "attachment_revision", "object_version", "sha256", "name"]
            let before = fixture.device.signaturesProduced
            for key in keys {
                changes.add(key)
                await refuses(action, key)
            }
            XCTAssertEqual(fixture.device.signaturesProduced, before)
            XCTAssertTrue(fixture.requests("/v1/commands/human_request_snooze").isEmpty)
        }
    }

    private func refuses(_ action: OwnerAction, _ key: String) async {
        do { try await action.verify(); XCTFail("Accepted changed \(key)") }
        catch { XCTAssertFalse(error is CancellationError) }
    }

    private nonisolated static func request(_ key: String) -> [String: Any] {
        var row = requestRow()
        if row.keys.contains(key) { row[key] = (row[key] as? Int).map { $0 + 1 } as Any? ?? "other" }
        return row
    }

    private nonisolated static func review(_ key: String) -> [String: Any] {
        var row = reviewContext()
        if var fields = row[key] as? [String: Any] {
            if key == "target_manifest" { fields["sha256"] = String(repeating: "b", count: 64) }
            else { fields["revision"] = 30 }
            row[key] = fields
        } else if key == "direction_cursor" {
            row[key] = "elsewhere"
        } else if var files = row["inspection_targets"] as? [[String: Any]], !files.isEmpty {
            files[0][key] = (files[0][key] as? Int).map { $0 + 1 } as Any? ?? "other"
            row["inspection_targets"] = files
        }
        return row
    }

    func testStatementReadsIntentAndMatchesExactFile() throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        let request = try form()
        let file = AnswerFile(objectID: "id", objectVersion: 5, sha256: fixtureDigest, name: "same", size: 123)
        var draft = RequestDraft(text: ["notes".opaqueID: "signed"], files: ["support".opaqueID: [file]])
        let action = try request.action(.partial, draft: draft, inspected: [], client: fixture.client)
        draft.text["notes".opaqueID] = "other"
        func statement() throws -> AnswerStatement {
            try AnswerStatement(.init(version: UUID(), response: .partial, action: action, draft: draft), for: request)
        }
        XCTAssertEqual(try statement().lines, ["What did you see? signed", "Add a supporting file same · 123 bytes"])
        let other = AnswerFile(objectID: "id", objectVersion: 6, sha256: fixtureDigest, name: "same", size: 123)
        draft.files["support".opaqueID] = [other]
        XCTAssertThrowsError(try statement())
    }

    func testChangesWhileAuthorizingNeverReachTheDeviceSigner() async throws {
        let wanted = Record<String>(), applying = Record<String>()
        let fixture = try OwnerFixture(onPresence: {
            applying.add(wanted.values.last ?? "")
        }) { request, reply, _ in
            let field = applying.values.last ?? ""
            if request.path.hasSuffix("/requests/request-1") {
                OwnerFixture.respond(reply, data: Self.request(field))
            } else if request.path.hasSuffix("/review-requests/review-1/context") {
                OwnerFixture.respond(reply, data: Self.review(field))
            } else { return false }
            return true
        }
        try await fixture.withSession { _ in
            let desk = RequestDesk.of(fixture.client, target)
            try await desk.open()
            _ = desk.edit("notes", .string("survives"), from: NativeDraftSource().next(), seen: 0)
            try await desk.flush()
            let signatures = fixture.device.signaturesProduced
            for field in ["form_revision", "direction_cursor", "object_version", "target_manifest"] {
                applying.add("")
                wanted.add(field)
                fixture.device.permit()
                try await refuseSend(desk)
                XCTAssertEqual(fixture.device.signaturesProduced, signatures, field)
                XCTAssertEqual(desk.draft.text["notes".opaqueID], "survives")
            }
            XCTAssertTrue(fixture.requests("/v1/commands/human_request_answer").isEmpty)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 4)
        }
    }

    private func refuseSend(_ desk: RequestDesk) async throws {
        let plan = try desk.plan(.partial)
        let permit = try desk.reserve(plan)
        do { _ = try await desk.send(plan, permit: permit); XCTFail("Stale read signed") }
        catch { XCTAssertEqual(error as? WatchIssue, .changed) }
    }

    private func form(_ revision: Int = 7) throws -> OwnerRequest {
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        return try OwnerRequest(entry: entry, request: wire(requestRow(form: revision, withReview: false)), review: .null)
    }
}
