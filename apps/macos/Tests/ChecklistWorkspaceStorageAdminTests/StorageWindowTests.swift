import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceStorageAdmin

@MainActor
final class StorageWindowTests: XCTestCase {
    private let editor = DraftScope(projectID: nil, form: "storage.shared.edit_retention")
    private let target = DraftScope(projectID: nil, form: "backup_retention_set")

    private func loseReply(_ fixture: OwnerFixture) async throws -> StorageAdminDesk {
        let desk = StoragePrompts().desk(fixture.client)
        _ = try await desk.read()
        _ = try await desk.draft("edit_retention", values: ["keep": "3"])
        fixture.device.permit()
        let lost = try await desk.propose("save_retention")
        XCTAssertTrue(lost.json.contains("check_operation"))
        return desk
    }

    private func waiting(_ client: ChecklistClient) async throws -> StorageAdminDesk {
        let desk = StoragePrompts().desk(client)
        let page = try await desk.read()
        XCTAssertTrue(page.json.contains("check_operation"))
        return desk
    }

    private func assertRestored(_ page: AdminSnapshot) throws {
        XCTAssertFalse(page.json.contains("check_operation"))
        XCTAssertFalse(page.json.contains("retry_original"))
        XCTAssertFalse(page.json.contains("Receipt"))
        let snapshot = try JSONDecoder().decode(WatchValue.self, from: Data(page.json.utf8))
        XCTAssertEqual(snapshot["status"].string, "stale")
        let groups = snapshot["display"]["groups"].array
        let form = try XCTUnwrap(groups.first { $0["editor"].string == "edit_retention" })
        XCTAssertEqual(form["values"]["keep"].string, "3")
    }

    func testAbsentCommandReleasesEveryWaitAndRetryWithoutResending() async throws {
        let service = StorageService()
        service.lost.add(true)
        let proven = Record<Bool>()
        let fixture = try OwnerFixture { request, reply, script in
            guard let id = service.effects.values.first, request.path == "/v1/commands/" + id
            else { return service.route(request, reply, script) }
            let headers = proven.values.isEmpty ? [:] : ["Cache-Control": "no-store"]
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: headers)
            return true
        }
        try await fixture.withSession { scope in
            let original = try await loseReply(fixture)
            let first = try await waiting(fixture.client)
            let second = try await waiting(fixture.client)
            let uncertain = try await first.propose("check_operation")
            XCTAssertTrue(uncertain.json.contains("check_operation"))
            proven.add(true)
            let retryable = try await original.propose("check_operation")
            XCTAssertTrue(retryable.json.contains("retry_original"))
            try await assertRestored(first.propose("check_operation"))
            try await assertRestored(second.read())
            try await assertRestored(original.propose("retry_original"))
            let saved = try await fixture.client.draftSnapshot(editor, in: scope)
            XCTAssertNotNil(saved.data)
            let cleared = try await fixture.client.featureCommand(for: target)
            XCTAssertNil(cleared)
            XCTAssertEqual(service.effects.values.count, 1)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
        }
    }

    func testLateReceiptCannotRetireIdenticalReplacementOrItsNewerDraft() async throws {
        let service = StorageService()
        service.lost.add(true)
        let held = Record<LoopbackHTTPS.Reply>()
        let fixture = try OwnerFixture { request, reply, script in
            if let id = service.effects.values.first, request.path == "/v1/commands/" + id, held.values.isEmpty {
                held.add(reply)
                return true
            }
            return service.route(request, reply, script)
        }
        try await fixture.withSession { scope in
            let first = try await loseReply(fixture)
            let second = try await waiting(fixture.client)
            let old = try XCTUnwrap(service.effects.values.first)
            let lookup = Task { try await second.propose("check_operation") }
            defer { lookup.cancel() }
            let deadline = ContinuousClock.now + .seconds(10)
            while held.values.isEmpty && ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
            let reply = try XCTUnwrap(held.values.first)
            service.keep.add(3)
            let recorded = try await first.propose("check_operation")
            XCTAssertTrue(recorded.json.contains("recorded"))
            service.keep.add(2)
            let replacement = try await loseReply(fixture)
            let newer = try XCTUnwrap(service.effects.values.last)
            XCTAssertNotEqual(old, newer)
            let before = try await fixture.client.draftSnapshot(editor, in: scope)
            XCTAssertNotNil(before.data)
            reply.json(OwnerFixture.receipt(old, data: ["backup_keep_count": 3]), headers: ["Cache-Control": "no-store"])
            try await assertRestored(lookup.value)
            let after = try await fixture.client.draftSnapshot(editor, in: scope)
            XCTAssertEqual(after.data, before.data)
            let retained = try await fixture.client.featureCommand(for: target)
            XCTAssertEqual(retained?.id, newer)
            XCTAssertEqual(service.effects.values.count, 2)
            replacement.end()
        }
    }
}
