@testable import ChecklistPreferences
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
import Foundation
import XCTest

@MainActor
final class StorageAdminHandoffTests: XCTestCase {
    func testStorageStatusAndAttentionGuardExactFailureLinksAndDismissal() throws {
        let scope = try StorageAdminFixture.scope(), latest = StorageAdminFixture.failureRecord(dismissed: false)
        let status = StorageStatus(try wire([
            "latest": latest, "managed_bytes": 4096, "retained_bytes": -1,
            "last_verified_backup": ["backup_id": "verified-1", "verified_at": StorageAdminFixture.isoTime],
            "last_verified_rehearsal": ["backup_id": "rehearsal-1", "verified_at": StorageAdminFixture.isoTime],
            "automatic_backup": ["status": "unobserved", "next_run_at": StorageAdminFixture.isoTime]
        ]), scope: scope)
        XCTAssertEqual(status.verifiedBackup?.backup, "verified-1")
        XCTAssertEqual(status.rehearsal?.backup, "rehearsal-1")
        XCTAssertEqual(status.automaticStatus, "Schedule unobserved")
        XCTAssertNil(status.nextRun)
        XCTAssertEqual(status.managedBytes, 4096)
        XCTAssertNil(status.retainedBytes)

        let attention = try XCTUnwrap(status.attention)
        XCTAssertEqual(attention.links.map(\.id), [
            .ticket(project: "p", id: "t-1"), .request(project: "p", id: "req-1"), .note(project: "p", ticket: "t-1", id: "note-1")
        ])
        let dismiss = try attention.dismiss()
        XCTAssertEqual(dismiss.intent.method, "backup_attention_dismiss")
        XCTAssertEqual(dismiss.check?.path, ["v1", "queries", "storage_status"])
        XCTAssertEqual(dismiss.check?.value, try wire(latest))
        XCTAssertTrue(dismiss.matchesReceipt(try wire(["failure_id": "failed-1", "dismissed": true])))
        XCTAssertFalse(dismiss.matchesReceipt(try wire(["failure_id": "other", "dismissed": true])))
        XCTAssertNil(BackupAttention(try wire(StorageAdminFixture.failureRecord(dismissed: true)), scope: scope))
    }

    func testBackupVerificationAndPortableExportIsolationRejectTampering() async throws {
        let (exportID, manifestID, partA, partB) = (UUID(), UUID(), UUID(), UUID())
        let export = try XCTUnwrap(PortableBackupExport(try wire([
            "export_id": exportID.uuidString, "manifest_id": manifestID.uuidString,
            "manifest_sha256": fixtureDigest, "part_count": 2
        ]), project: "p"))
        XCTAssertNoThrow(try StorageAdminFixture.portableManifest(exportID, project: "p", parts: [partA, partB]).verify(export))
        XCTAssertThrowsError(try StorageAdminFixture.portableManifest(exportID, project: "other", parts: [partA, partB]).verify(export))
        XCTAssertThrowsError(try StorageAdminFixture.portableManifest(exportID, project: "p", parts: [partA, partA]).verify(export))
        XCTAssertThrowsError(try StorageAdminFixture.portableManifest(exportID, project: "p", parts: [partA, manifestID]).verify(export))
        XCTAssertNil(PortableBackupExport(try wire([
            "export_id": exportID.uuidString, "manifest_id": manifestID.uuidString, "manifest_sha256": "short", "part_count": 1
        ]), project: "p"))

        let backupID = UUID().uuidString.lowercased()
        let exportCmd = try StorageIntent(backup: backupID, project: "p", fields: ["format_version": .integer(1)]).intent
        XCTAssertEqual(exportCmd.route, ["v1", "backups", backupID, "export"])
        XCTAssertEqual(exportCmd.pathArgumentNames, ["backup_id"])
        XCTAssertEqual(exportCmd.target.projectID, "p")

        let tampered = Record<Bool>()
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == "/v1/commands/backup_create", service.verifiesCommand(request),
               let id = request.headers["checklist-command-id"] {
                reply.json(["command_id": id, "command_outcome": "succeeded", "operation_id": backupID,
                            "data": ["backup_id": backupID, "manifest_sha256": fixtureDigest]])
                return true
            }
            guard request.path == "/v1/backups/" + backupID else { return false }
            OwnerFixture.respond(reply, data: [
                "backup_id": backupID, "status": "complete",
                "manifest_sha256": tampered.values.isEmpty ? fixtureDigest : StorageAdminFixture.altDigest,
                "verified_at": StorageAdminFixture.isoTime
            ])
            return true
        }
        try await fixture.withSession { _ in
            let storage = StorageClient(fixture.client), action = StorageAction()
            fixture.device.permit()
            await action.submitReviewed(using: storage) { try StorageIntent("backup_create") }
            let good = try XCTUnwrap(action.result)
            XCTAssertEqual(good.operation, backupID)
            XCTAssertEqual(fixture.requests("/v1/backups/" + backupID).count, 1)
            tampered.add(true)
            do { try await storage.verifyBackupReceipt(good); XCTFail("Tampered digest must fail") } catch ClientError.integrity {}
        }
    }

    func testRestoreIsolationPrunePreviewDigestAndProtectionBoundaries() throws {
        let isolated = try wire(["backup_id": "snap-1", "manifest_sha256": fixtureDigest, "state": "complete", "existing_store_preserved": true])
        let prepare = try XCTUnwrap(BackupRestorePreview(isolated, backup: "snap-1", digest: fixtureDigest)).prepare()
        XCTAssertEqual(prepare.intent.method, "restore_create")
        XCTAssertEqual(prepare.check?.path, ["v1", "backups", "snap-1"])
        XCTAssertEqual(prepare.check?.value, .string(fixtureDigest))
        XCTAssertNil(BackupRestorePreview(try wire([
            "backup_id": "snap-1", "manifest_sha256": fixtureDigest, "state": "complete", "existing_store_preserved": false
        ]), backup: "snap-1", digest: fixtureDigest))
        XCTAssertNil(BackupRestorePreview(isolated, backup: "snap-1", digest: StorageAdminFixture.altDigest))
        XCTAssertNil(BackupRestorePreview(isolated, backup: "snap-2", digest: fixtureDigest))

        let rows: [[String: Any]] = [
            ["backup_id": "latest-1", "state": "complete", "prune": false, "keep_reasons": ["latest_verified"]],
            ["backup_id": "hist-1", "state": "complete", "prune": false, "keep_reasons": ["protected_upgrade"], "upgrade_protection": "historical"],
            ["backup_id": "00000000-0000-4000-8000-000000000091", "state": "incomplete", "revision": 3,
             "manifest_sha256": fixtureDigest, "upgrade_protection": NSNull(), "prune": true, "keep_reasons": []]
        ]
        let plan = try XCTUnwrap(BackupPlan(try wire(["preview_sha256": fixtureDigest, "prune_count": 1, "snapshots": rows]),
                                            incomplete: true, latestVerified: "latest-1"))
        let retireIntent = try plan.apply().intent
        XCTAssertEqual(retireIntent.method, "backup_incomplete_retire")
        XCTAssertEqual(try StorageAdminFixture.decodeFields(retireIntent), ["preview_sha256": .string(fixtureDigest)])
        XCTAssertNil(BackupPlan(try wire([
            "preview_sha256": fixtureDigest, "prune_count": 1,
            "snapshots": [["backup_id": "latest-1", "state": "complete", "prune": true, "keep_reasons": []]]
        ]), incomplete: false, latestVerified: "latest-1"))

        let historical = try XCTUnwrap(plan.rows.first(where: \.historicalProtection))
        XCTAssertThrowsError(try historical.pin(set: false, retireHistoricalProtection: true, latestVerified: "hist-1"))
        let retirePin = try historical.pin(set: false, retireHistoricalProtection: true, latestVerified: "latest-1")
        XCTAssertEqual(try StorageAdminFixture.decodeFields(retirePin.intent)["retire_upgrade_protection"], .boolean(true))
        XCTAssertTrue(retirePin.matchesReceipt(
            try wire(["backup_id": "hist-1", "pinned": false, "upgrade_protection": NSNull()])
        ))
    }

    func testMissingFileSettlementAndProjectArchiveJobGuards() throws {
        let scope = try StorageAdminFixture.scope()
        let histRow: [String: Any] = [
            "family": "historical_backup_catalog", "record_id": "cat-1", "project_id": NSNull(),
            "relative_path": "objects/backup-catalogs/cat-1", "revision": 5, "state": "unsettled", "settlement_available": true
        ]
        let page = try MissingStoragePage(try wire(["project_id": "p", "files": [histRow], "next_after": "c1"]),
                                          query: MissingStorageQuery(project: "p", historical: true, after: nil), scope: scope)
        let settle = try XCTUnwrap(page.rows.first).settle()
        XCTAssertEqual(settle.intent.method, "storage_missing_settle")
        XCTAssertEqual(settle.check?.exactRow, true)
        XCTAssertEqual(try StorageAdminFixture.decodeFields(settle.intent), [
            "project_id": .string("p"), "family": .string("historical_backup_catalog"), "record_id": .string("cat-1"),
            "relative_path": .string("objects/backup-catalogs/cat-1"), "expected_revision": .integer(5)
        ])
        XCTAssertTrue(settle.matchesReceipt(try wire([
            "family": "historical_backup_catalog", "record_id": "cat-1", "project_id": NSNull(),
            "relative_path": "objects/backup-catalogs/cat-1", "revision": 5, "state": "settled", "settlement_available": false,
            "loss": ["family": "historical_backup_catalog", "record_id": "cat-1", "relative_path": "objects/backup-catalogs/cat-1",
                     "found_at": StorageAdminFixture.isoTime, "last_known_sha256": fixtureDigest, "last_known_size": 128]
        ])))

        XCTAssertFalse(settle.matchesReceipt(try wire(histRow)))
        let policy = try XCTUnwrap(ArchiveStoragePolicy().value)
        let snapshot = ProjectStorageSnapshot(
            value: .object(["id": .string("p"), "revision": .integer(9), "settings_revision": .integer(2), "archive_storage": policy]),
            etag: "\"9-\(fixtureDigest)\"", scope: scope
        )
        let archiveWrite = try storagePolicyIntent("archive_storage_settings", project: "p", field: "archive_storage", value: policy, observed: snapshot)
        XCTAssertEqual(try StorageAdminFixture.decodeFields(archiveWrite.intent), [
            "project_id": .string("p"), "archive_storage": policy, "expected_revision": .integer(9), "settings_revision": .integer(2)
        ])
        let closedWrite = try storagePolicyIntent("project_edit", project: "p", field: "ticket_cleanup", value: ClosedStoragePolicy().value, observed: snapshot)
        XCTAssertEqual(Set(try StorageAdminFixture.decodeFields(closedWrite.intent).keys), ["project_id", "expected_revision", "ticket_cleanup"])
        XCTAssertThrowsError(try storagePolicyIntent("archive_storage_settings", project: "p", field: "archive_storage",
                                                     value: policy, observed: .init(value: snapshot.value, etag: nil, scope: scope)))

        let job = try wire(["id": "job-1", "project_id": "p", "task_id": "t-1", "revision": 3, "state": "suspended", "can_cancel_remaining": true])
        XCTAssertEqual(try TicketStorageIntent.job(project: "p", ticket: "t-1", observed: job, retry: false).intent.method, "cleanup_job_cancel")
        XCTAssertEqual(try TicketStorageIntent.job(project: "p", ticket: "t-1", observed: job, retry: true).intent.method, "cleanup_job_retry")
        XCTAssertThrowsError(try TicketStorageIntent.job(project: "p", ticket: "wrong", observed: job, retry: true))
        XCTAssertThrowsError(try TicketStorageIntent.undo(project: "p", ticket: "t-1", observed: try wire(["id": "t-1", "archived": false, "revision": 4])))
    }
}

private enum StorageAdminFixture {
    static let isoTime = "2026-12-26T18:00:00Z", altDigest = String(repeating: "c", count: 64)

    static func scope() throws -> InstallationScope {
        InstallationScope(origin: try ServerOrigin("https://localhost"), serverID: "srv-admin",
                          incarnation: "inc-1", authorityEpoch: "1", issuer: "owner", issuerGeneration: "1")
    }

    static func failureRecord(dismissed: Bool) -> [String: Any] {
        ["backup_id": "failed-1", "state": "incomplete", "failure_code": "NOT_FOUND",
         "attention_dismissed_at": dismissed ? isoTime : NSNull(),
         "project_id": "p", "task_id": "t-1", "request_id": "req-1", "note_id": "note-1"]
    }

    static func decodeFields(_ intent: OwnerIntent) throws -> [String: WatchValue] {
        try JSONDecoder().decode([String: WatchValue].self, from: intent.arguments)
    }

    static func portableManifest(_ export: UUID, project: String, parts: [UUID]) throws -> PortableBackupExport.Manifest {
        let entries = parts.map { ["id": $0.uuidString, "bytes": 16, "sha256": Array(repeating: 7, count: 32)] as [String: Any] }
        let data = try JSONSerialization.data(withJSONObject: [
            "format": "portable_export", "version": 1, "export_id": export.uuidString, "project_id": project, "parts": entries
        ])
        return try JSONDecoder().decode(PortableBackupExport.Manifest.self, from: data)
    }
}
