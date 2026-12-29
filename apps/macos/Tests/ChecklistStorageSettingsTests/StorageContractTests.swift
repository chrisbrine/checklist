import ChecklistTestFixtures
import Foundation
import XCTest
import ChecklistOwner
@testable import ChecklistPreferences
@testable import ChecklistTransport

final class StorageContractTests: XCTestCase {
    func testPruneRejectsLatestVerifiedOrAnyProtectedMember() throws {
        let digest = fixtureDigest
        let valid = try plan(digest: digest, rows: [
            backup("latest", prune: false, reasons: ["latest_verified"]),
            backup("pinned", prune: false, reasons: ["owner_pinned"]),
            backup("eligible", prune: true)
        ])
        let reviewed = try XCTUnwrap(BackupPlan(valid, incomplete: false, latestVerified: "latest"))
        let intent = try reviewed.apply().intent
        XCTAssertEqual(intent.method, "backup_prune")
        XCTAssertEqual(try fields(intent), ["preview_sha256": .string(digest)])
        let malformed = try plan(digest: digest, rows: [backup("latest", prune: true)])
        XCTAssertNil(BackupPlan(malformed, incomplete: false, latestVerified: "latest"))
        let protected = try plan(digest: digest, rows: [backup("protected", prune: true, reasons: ["protected_upgrade"])])
        XCTAssertNil(BackupPlan(protected, incomplete: false, latestVerified: nil))
    }

    func testRestoreBindsVerifiedIDAndDigest() throws {
        let data = try wire(["backup_id": "snapshot", "manifest_sha256": fixtureDigest,
                             "state": "complete", "existing_store_preserved": true])
        XCTAssertNil(BackupRestorePreview(data, backup: "other", digest: fixtureDigest))
        XCTAssertNil(BackupRestorePreview(data, backup: "snapshot", digest: String(repeating: "b", count: 64)))
        let reviewed = try XCTUnwrap(BackupRestorePreview(data, backup: "snapshot", digest: fixtureDigest))
        let prepare = try reviewed.prepare()
        XCTAssertEqual(prepare.check?.path, ["v1", "backups", "snapshot"])
        XCTAssertEqual(try fields(prepare.intent), ["backup_id": .string("snapshot"), "manifest_sha256": .string(fixtureDigest)])
    }

    func testMissingSettlementKeepsExactFamilyAuthorityAndRevision() throws {
        let row = ["family": "source_capture", "record_id": "capture", "project_id": "p",
                   "state": "unsettled", "relative_path": "projects/p/shared/capture",
                   "authority_record_id": "source", "revision": 7] as [String: Any]
        let missing = try XCTUnwrap(MissingStorageRow(wire(row)))
        let scope = InstallationScope(origin: try ServerOrigin("https://localhost"), serverID: "server",
                                      incarnation: "incarnation", authorityEpoch: "1", issuer: "owner", issuerGeneration: "1")
        let foreign = MissingStorageQuery(project: "other", historical: false, after: nil)
        XCTAssertThrowsError(try MissingStorageSelection(row: missing, query: foreign, scope: scope).settle())
        let query = MissingStorageQuery(project: "p", historical: false, after: nil)
        let args = try fields(MissingStorageSelection(row: missing, query: query, scope: scope).settle().intent)
        XCTAssertEqual(args["authority_record_id"], .string("source"))
        XCTAssertEqual(args["expected_revision"], .integer(7))
        let historical = try XCTUnwrap(MissingStorageRow(wire(row.merging(["family": "historical_backup_catalog"]) { _, new in new })))
        XCTAssertFalse(historical.canSettle(project: "p"))
        let uncertain = try XCTUnwrap(MissingStorageRow(wire(row.merging(["state": "uncheckable"]) { _, new in new })))
        XCTAssertFalse(uncertain.canSettle(project: "p"))
    }

    func testProjectStorageWritesOnlyTheChosenSetting() throws {
        let policy = try XCTUnwrap(ArchiveStoragePolicy().value)
        let scope = InstallationScope(origin: try ServerOrigin("https://localhost"), serverID: "server",
                                      incarnation: "incarnation", authorityEpoch: "1", issuer: "owner", issuerGeneration: "1")
        let observation = ProjectStorageSnapshot(
            value: .object(["id": .string("p"), "revision": .integer(14), "settings_revision": .integer(4),
                            "archive_storage": policy]), etag: "\"14-\(fixtureDigest)\"", scope: scope
        )
        let archive = try storagePolicyIntent("archive_storage_settings", project: "p", field: "archive_storage",
                                              value: policy, observed: observation)
        XCTAssertEqual(try fields(archive.intent), [
            "project_id": .string("p"), "expected_revision": .integer(14),
            "settings_revision": .integer(4), "archive_storage": policy
        ])
        let closed = try storagePolicyIntent("project_edit", project: "p", field: "ticket_cleanup",
                                             value: ClosedStoragePolicy().value, observed: observation)
        XCTAssertEqual(Set(try fields(closed.intent).keys), ["project_id", "expected_revision", "ticket_cleanup"])
        XCTAssertThrowsError(try storagePolicyIntent("project_edit", project: "other", field: "ticket_cleanup",
                                                      value: .null, observed: observation))
    }

    func testArchivePolicyDoesNotPresentInventedDefaultsForAnOmittedField() throws {
        XCTAssertNil(ArchiveStoragePolicy.observed(.null))
        let current = try wire(["preset": "keep_originals", "large_original_bytes": 23, "retained_budget_bytes": 51])
        XCTAssertEqual(ArchiveStoragePolicy.observed(current)?.value, current)
    }

    func testDesignationAndBackupAttentionUseCurrentRecord() throws {
        let current = try wire(["revision": 9, "designation": ["session_id": "fixture-session"]])
        let revoke = try OrchestratorDesignation.revoke(current)
        XCTAssertNil(revoke.intent.target.projectID)
        XCTAssertEqual(try fields(revoke.intent), ["action": .string("revoke"), "expected_revision": .integer(9)])
        XCTAssertThrowsError(try OrchestratorDesignation.revoke(wire(["revision": 9])))
        let failure = try wire(["backup_id": "failed", "state": "incomplete", "failure_code": "NOT_FOUND"])
        XCTAssertEqual(try BackupAttention(failure)?.dismiss().check?.value, failure)
        XCTAssertNil(try BackupAttention(wire(["backup_id": "failed", "state": "incomplete", "failure_code": "TIMEOUT"])))
    }

    func testPortableManifestBindsProjectAndPartList() throws {
        let exportID = UUID()
        let manifestID = UUID()
        let a = UUID()
        let receipt = try wire(["export_id": exportID.uuidString, "manifest_id": manifestID.uuidString,
                                "manifest_sha256": fixtureDigest, "part_count": 2])
        let export = try XCTUnwrap(PortableBackupExport(receipt, project: "p"))
        XCTAssertNoThrow(try manifest(exportID, project: "p", parts: [a, UUID()]).verify(export))
        XCTAssertThrowsError(try manifest(exportID, project: "other", parts: [a, UUID()]).verify(export))
        XCTAssertThrowsError(try manifest(exportID, project: "p", parts: [a, a]).verify(export))
        XCTAssertThrowsError(try manifest(exportID, project: "p", parts: [a, manifestID]).verify(export))
        let command = try StorageIntent(backup: a.uuidString, project: "p", fields: ["format_version": .integer(1)]).intent
        XCTAssertEqual(command.route, ["v1", "backups", a.uuidString, "export"])
        XCTAssertEqual(command.pathArgumentNames, ["backup_id"])
    }

    func testCleanupRequiresMatchingTicketAndSuspendedState() throws {
        let job = try wire(["id": "j", "project_id": "p", "task_id": "t", "revision": 2,
                            "state": "suspended", "can_cancel_remaining": true])
        let retry = try TicketStorageIntent.job(project: "p", ticket: "t", observed: job, retry: true)
        XCTAssertEqual(try fields(retry.intent)["expected_revision"], .integer(2))
        XCTAssertThrowsError(try TicketStorageIntent.job(project: "p", ticket: "different", observed: job, retry: true))
        let exact = try wire(["id": "t", "archived": true, "revision": 10])
        XCTAssertEqual(try fields(TicketStorageIntent.undo(project: "p", ticket: "t", observed: exact).intent)["undo"], .boolean(true))
    }

    private func fields(_ intent: OwnerIntent) throws -> [String: WatchValue] {
        try JSONDecoder().decode([String: WatchValue].self, from: intent.arguments)
    }

    private func backup(_ id: String, prune: Bool, reasons: [String] = []) -> [String: Any] {
        ["backup_id": id, "prune": prune, "state": "complete", "keep_reasons": reasons]
    }

    private func plan(digest: String, rows: [[String: Any]]) throws -> WatchValue {
        try wire(["preview_sha256": digest, "prune_count": rows.filter { $0["prune"] as? Bool == true }.count, "snapshots": rows])
    }

    private func manifest(_ export: UUID, project: String, parts: [UUID]) throws -> PortableBackupExport.Manifest {
        let members = parts.map { ["id": $0.uuidString, "bytes": 10, "sha256": Array(repeating: 10, count: 32)] as [String: Any] }
        let data = try JSONSerialization.data(withJSONObject: [
            "format": "portable_export", "version": 1, "export_id": export.uuidString,
            "project_id": project, "parts": members
        ])
        return try JSONDecoder().decode(PortableBackupExport.Manifest.self, from: data)
    }
}
