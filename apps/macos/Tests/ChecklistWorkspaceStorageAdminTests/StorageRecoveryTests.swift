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

    func testProjectRecoversOrdinaryMissingFile() async throws {
        let service = StorageService()
        let intent = try StorageIntent("storage_missing_settle", project: "p", key: "managed:item",
            fields: ["family": .string("managed"), "record_id": .string("item"),
                     "relative_path": .string("private/item"), "expected_revision": .integer(7)])
        try await recover(service, intent, invalid: [], valid: "managed")
    }

    private func assertProjectLeavesCatalog(_ client: ChecklistClient, target: DraftScope, id: String) async throws {
        let project = StoragePrompts().desk(client, fixed: true)
        let snapshot = try await project.read()
        XCTAssertTrue(snapshot.json.contains("edit_cleanup"))
        XCTAssertFalse(snapshot.json.contains("check_operation"))
        let refused = try await project.propose("check_operation")
        XCTAssertFalse(refused.json.contains("Receipt"))
        XCTAssertFalse(refused.json.contains("Last Known"))
        let saved = try await client.featureCommand(for: target)
        XCTAssertEqual(saved?.id, id)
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
            if valid == "settled" {
                let id = try XCTUnwrap(service.effects.values.first)
                let target = original.intent.target
                try await assertProjectLeavesCatalog(replacement, target: target, id: id)
                service.receipt.add(valid)
                _ = try await replacement.recoverCommand(id)
                try await assertProjectLeavesCatalog(replacement, target: target, id: id)
            }
            let desk = StoragePrompts().desk(replacement, fixed: valid == "managed")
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
            let page = try await desk.read()
            XCTAssertTrue(page.json.contains("check_operation"))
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
