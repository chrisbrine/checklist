import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceStorageAdmin

@MainActor
final class StorageDraftTests: XCTestCase {
    private let cleanup = DraftScope(projectID: "p", form: "storage.shared.edit_cleanup")
    private let archive = DraftScope(projectID: "p", form: "storage.shared.edit_archive")
    private let retention = DraftScope(projectID: nil, form: "storage.shared.edit_retention")

    func testLiveRereadKeepsOnlyTheSameAuthorizedEditorScope() async throws {
        let fixture = try OwnerFixture(route: StorageService().route)
        try await fixture.withSession { _ in
            let first = StorageScreen.project(.init(id: "p", name: "Birch"))
            XCTAssertFalse(first.sameEditor(as: .project(.init(id: "other", name: "Birch"))))
            XCTAssertFalse(first.sameEditor(as: .home))
            for fixed in [true, false] {
                let desk = StoragePrompts().desk(fixture.client, fixed: fixed)
                let initial = try await displayScope(desk.read())
                let reread = try await displayScope(desk.read())
                XCTAssertEqual(initial, reread)
                desk.end()
                let remount = try await displayScope(desk.read())
                XCTAssertNotEqual(initial, remount)
            }
        }
    }

    private func displayScope(_ page: AdminSnapshot) throws -> String {
        let payload = try JSONDecoder().decode(WatchValue.self, from: Data(page.json.utf8))
        return try XCTUnwrap(payload["display"]["scope"].string)
    }

    func testSaveOnlyArchivePreservesDaysAndReclaimsTheMatchingSlot() async throws {
        let service = StorageService()
        let fixture = try OwnerFixture(route: service.route)
        let client = fixture.client
        try await fixture.withSession { scope in
            let desk = StoragePrompts().desk(client, fixed: true)
            _ = try await desk.read()
            _ = try await desk.draft("edit_cleanup", values: ["days": "10", "done": "true", "purge": "true"])
            let edited = try await desk.draft("edit_archive", values: ["preset": "keep_originals", "threshold": "55",
                                                                      "budget": "80", "unit": "bytes"])
            XCTAssertTrue(edited.json.contains("saved"))
            for i in 0..<30 {
                try await client.saveDraft(Data([1]), target: .init(projectID: "p", form: "other-\(i)"))
            }
            let before = try await client.draftSnapshot(cleanup, in: scope)
            XCTAssertEqual(before.capacity.targets.count, 32)
            fixture.device.permit(2)
            let saved = try await desk.propose("save_archive")
            XCTAssertTrue(saved.json.contains("recorded"))
            XCTAssertEqual(service.budget.values.last, 80)
            XCTAssertEqual(try fields(saved, "edit_cleanup")["days"].string, "10")
            let released = try await client.draftSnapshot(archive, in: scope)
            XCTAssertNil(released.data)
            XCTAssertEqual(released.capacity.targets.count, 31)
            service.purge.add(false)
            service.revision.add(6)
            let fresh = try await desk.propose("refresh")
            XCTAssertEqual(try fields(fresh, "edit_cleanup")["purge"].string, "false")
            desk.end()
            let restored = try await desk.read()
            XCTAssertEqual(try fields(restored, "edit_cleanup")["days"].string, "10")
            let answer = try await desk.propose("save_cleanup")
            XCTAssertTrue(answer.json.contains("recorded"))
            XCTAssertEqual(service.days.values.last, 10)
            XCTAssertEqual(service.purge.values.last, false)
            let after = try await client.draftSnapshot(cleanup, in: scope)
            XCTAssertNil(after.data)
            XCTAssertEqual(after.capacity.targets.count, 30)
        }
    }

    func testStaleRefreshShowsBothValuesWithoutRestoringUntouchedSettings() async throws {
        let service = StorageService()
        let fixture = try OwnerFixture(route: service.route)
        let desk = StoragePrompts().desk(fixture.client, fixed: true)
        try await fixture.withSession { _ in
            let initial = try await desk.read()
            XCTAssertEqual(try fields(initial, "edit_cleanup")["purge"].string, "true")
            _ = try await desk.draft("edit_cleanup", values: ["days": "12", "done": "true", "purge": "true"])
            service.revision.add(5)
            service.purge.add(false)
            service.days.add(48)
            let refused = try await desk.propose("save_cleanup")
            XCTAssertTrue(refused.json.contains("stale"))
            let refreshed = try await desk.propose("refresh")
            XCTAssertTrue(refreshed.json.contains("Current Days"))
            XCTAssertTrue(refreshed.json.contains("48"))
            XCTAssertEqual(try fields(refreshed, "edit_cleanup")["days"].string, "12")
            XCTAssertEqual(try fields(refreshed, "edit_cleanup")["purge"].string, "false")
            XCTAssertTrue(service.effects.values.isEmpty)
        }
    }

    func testARecoveredReceiptKeepsAnotherWindowsNewerEdit() async throws {
        let service = StorageService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { scope in
            let first = StoragePrompts().desk(fixture.client)
            let second = StoragePrompts().desk(fixture.client)
            _ = try await first.read()
            _ = try await first.draft("edit_retention", values: ["keep": "3"])
            _ = try await second.read()
            service.lost.add(true)
            fixture.device.permit()
            let lost = try await first.propose("save_retention")
            XCTAssertTrue(lost.json.contains("pending"))
            let changed = try await second.draft("edit_retention", values: ["keep": "5"])
            XCTAssertTrue(changed.json.contains("saved"))
            service.keep.add(3)
            let done = try await first.propose("check_operation")
            XCTAssertTrue(done.json.contains("recorded"))
            XCTAssertEqual(try fields(done, "edit_retention")["keep"].string, "5")
            let after = try await fixture.client.draftSnapshot(retention, in: scope)
            XCTAssertNotNil(after.data)
        }
    }

    private func fields(_ page: AdminSnapshot, _ name: String) throws -> WatchValue {
        let payload = try JSONDecoder().decode(WatchValue.self, from: Data(page.json.utf8))
        let group = try XCTUnwrap(payload["display"]["groups"].array.first { $0["editor"].string == name })
        return group["values"]
    }
}

extension StorageDraftTests {
    private struct Sizes {
        let threshold: Int
        let budget: Int
        let unit: String

        init(_ threshold: Int, _ budget: Int, _ unit: String) {
            self.threshold = threshold
            self.budget = budget
            self.unit = unit
        }

        var factor: Int { unit == "mib" ? 1_048_576 : 1 }
        var fields: [String: String] {
            ["threshold": String(threshold), "budget": String(budget), "unit": unit, "preset": "keep_originals"]
        }

        func install(_ service: StorageService) {
            service.threshold.add(threshold * factor)
            service.budget.add(budget * factor)
        }
    }

    func testThresholdStaysBoundToItsUnitWhenBudgetChanges() async throws {
        let mib = 1_048_576
        try await checkSizes(initial: Sizes(20, 50, "mib"), draft: Sizes(24, 50, "mib"),
                             current: Sizes(20 * mib, 50 * mib + 1, "bytes"), expected: Sizes(24 * mib, 50 * mib + 1, "bytes"))
        let old = Sizes(20 * mib, 50 * mib + 1, "bytes")
        try await checkSizes(initial: old, draft: Sizes(24 * mib + 1, old.budget, "bytes"),
                             current: Sizes(20, 60, "mib"), expected: Sizes(24 * mib + 1, 60 * mib, "bytes"))
        try await checkSizes(initial: old, draft: Sizes(24 * mib, old.budget, "bytes"),
                             current: Sizes(20, 60, "mib"), expected: Sizes(24, 60, "mib"))
    }

    func testBudgetAndUnitOnlyDraftsSurviveConcurrentChanges() async throws {
        let mib = 1_048_576
        try await checkSizes(initial: Sizes(20, 50, "mib"), draft: Sizes(20, 62, "mib"),
                             current: Sizes(9, 50 * mib, "bytes"), expected: Sizes(9, 62 * mib, "bytes"))
        try await checkSizes(initial: Sizes(20, 50, "mib"), draft: Sizes(20, 50, "bytes"),
                             current: Sizes(20 * mib, 50 * mib + 1, "bytes"), expected: Sizes(20, 50, "bytes"), conflict: true)
        try await checkSizes(initial: Sizes(20, 50, "bytes"), draft: Sizes(20, 50, "mib"),
                             current: Sizes(20, 52, "bytes"), expected: Sizes(20, 50, "mib"), conflict: true)
    }

    private func checkSizes(initial: Sizes, draft: Sizes, current: Sizes, expected: Sizes, conflict: Bool = false) async throws {
        let service = StorageService()
        initial.install(service)
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let desk = StoragePrompts().desk(fixture.client, fixed: true)
            _ = try await desk.read()
            _ = try await desk.draft("edit_archive", values: draft.fields)
            current.install(service)
            service.revision.add(5)
            let refreshed = try await desk.propose("refresh")
            desk.end()
            let restored = try await desk.read()
            for page in [refreshed, restored] {
                let values = try fields(page, "edit_archive")
                for (key, value) in expected.fields { XCTAssertEqual(values[key].string, value, key) }
                XCTAssertEqual(page.json.contains("Current Budget"), conflict)
            }
            fixture.device.permit()
            let saved = try await desk.propose("save_archive")
            XCTAssertTrue(saved.json.contains("recorded"))
            XCTAssertEqual(service.threshold.values.last, expected.threshold * expected.factor)
            XCTAssertEqual(service.budget.values.last, expected.budget * expected.factor)
        }
    }
}
