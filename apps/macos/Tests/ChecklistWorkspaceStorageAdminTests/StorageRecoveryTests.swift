import ChecklistPreferences
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceStorageAdmin

@MainActor
final class StorageRecoveryTests: XCTestCase {
    func testHistoricalSettlementAfterRestartRequiresExactLossRecord() async throws {
        let service = StorageService()
        let original = try StorageIntent("storage_missing_settle", project: "p", key: "historical_backup_catalog:item",
            fields: ["family": .string("historical_backup_catalog"), "record_id": .string("item"),
                     "relative_path": .string("private/item"), "expected_revision": .integer(7)])
        try await recover(service, original, invalid: ["missing", "wrongPath", "wrongRevision"], valid: "settled")
    }

    func testHistoricalRetirementAfterRestartRequiresProtectionRemoved() async throws {
        let service = StorageService()
        let original = try StorageIntent("backup_pin", key: service.backup, fields: [
            "backup_id": .string(service.backup), "pinned": .boolean(false), "retire_upgrade_protection": .boolean(true)
        ])
        try await recover(service, original, invalid: ["protected"], valid: "retired")
    }

    private func recover(_ service: StorageService, _ original: StorageIntent, invalid: [String], valid: String) async throws {
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            service.lost.add(true)
            fixture.device.permit()
            do {
                _ = try await fixture.client.sendOwnerCommand(original.intent, feature: original.feature()) {}
                XCTFail("Expected the reply to be lost")
            } catch ClientError.outcomeUnknown {}
            await fixture.client.close()
            let replacement = try await fixture.reopen()
            let stream = try await fixture.startStream(replacement)
            defer { stream.cancel() }
            let desk = StoragePrompts().desk(replacement)
            for kind in invalid {
                service.receipt.add(kind)
                let waiting = try await desk.read()
                XCTAssertTrue(waiting.json.contains("check_operation"))
                let result = try await desk.propose("check_operation")
                XCTAssertTrue(result.json.contains("pending"))
                XCTAssertFalse(result.json.contains("private/"))
                let saved = try await replacement.featureCommand(for: original.intent.target)
                XCTAssertEqual(saved?.id, service.effects.values.first)
                desk.end()
            }
            service.receipt.add(valid)
            _ = try await desk.read()
            let result = try await desk.propose("check_operation")
            XCTAssertTrue(result.json.contains("recorded"))
            XCTAssertFalse(result.json.contains("private/"))
            let saved = try await replacement.featureCommand(for: original.intent.target)
            XCTAssertNil(saved)
            XCTAssertEqual(service.effects.values.count, 1)
            await replacement.close()
        }
    }

    func testSettledUnrelatedFeaturesAreLeftAlone() async throws {
        let service = StorageService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let intent = try StorageIntent("project_edit", project: "p", key: "ticket_cleanup",
                                           fields: ["ticket_cleanup": .object(["closed_days": .integer(40)])])
            let other = CommandFeature(scope: intent.intent.target, content: Data("other feature".utf8))
            fixture.device.permit()
            let command = try await fixture.client.sendOwnerCommand(intent.intent, feature: other) {}
            let desk = StoragePrompts().desk(fixture.client)
            let home = try await desk.read()
            XCTAssertFalse(home.json.contains("check_operation"))
            let saved = try await fixture.client.featureCommand(for: intent.intent.target)
            XCTAssertEqual(saved?.id, command.id)
            let visible = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(visible.isEmpty)
            try await fixture.client.retireFeature(intent.intent.target, commandID: command.id)
        }
    }
}
