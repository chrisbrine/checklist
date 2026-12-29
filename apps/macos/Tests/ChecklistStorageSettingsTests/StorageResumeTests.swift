import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistPreferences
@testable import ChecklistTransport

@MainActor
final class StorageResumeTests: XCTestCase {
    func testHealthReadsVerifiedBackupRehearsalAndOnlyObservedSchedule() async throws {
        let reads = Record<Int>()
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/queries/storage_status" else { return false }
            let order = reads.add(1)
            let latest = ["backup_id": "incomplete", "state": "incomplete", "verified_at": StorageResumeFixture.time]
            var status: [String: Any] = ["latest": latest, "retained_bytes": -10, "managed_bytes": 32]
            status["automatic_backup"] = ["status": "unobserved", "reason": "capture_scheduler_unobserved",
                                          "next_run_at": StorageResumeFixture.time]
            if order == 1 {
                status["last_verified_backup"] = ["backup_id": "verified", "verified_at": StorageResumeFixture.time]
                status["last_verified_rehearsal"] = ["backup_id": "rehearsed", "verified_at": StorageResumeFixture.time]
                status["retained_bytes"] = 93
            }
            OwnerFixture.respond(reply, data: status)
            return true
        }
        try await fixture.withSession { _ in
            let storage = StorageClient(fixture.client)
            let verified = try await storage.storageStatus()
            XCTAssertEqual(verified?.latest["backup_id"].string, "incomplete")
            XCTAssertEqual(verified?.verifiedBackup?.backup, "verified")
            XCTAssertEqual(verified?.rehearsal?.backup, "rehearsed")
            XCTAssertEqual(verified?.managedBytes, 32)
            XCTAssertEqual(verified?.retainedBytes, 93)
            XCTAssertEqual(verified?.automaticStatus, "Schedule unobserved")
            XCTAssertNil(verified?.nextRun)
            let unrecorded = try await storage.storageStatus()
            XCTAssertNil(unrecorded?.verifiedBackup)
            XCTAssertNil(unrecorded?.rehearsal)
            XCTAssertNil(unrecorded?.retainedBytes)
            XCTAssertEqual(fixture.requests("/v1/queries/storage_status").count, 2)
        }
    }

    func testStorageOptionalReadsDoNotRetryAndPreserveScopeRefusals() async throws {
        let reads = Record<String>()
        let fixture = try OwnerFixture { request, reply, _ in
            guard ["/v1/queries/storage_status", "/v1/queries/storage_missing_list"].contains(request.path) else { return false }
            let count = reads.add(request.path)
            switch count {
            case 1: reply.json(404, ["error": ["code": "NOT_FOUND"]])
            case 2: reply.json(501, ["error": ["code": "NOT_IMPLEMENTED"]])
            default: reply.json(403, ["error": ["code": "SCOPE_DENIED"]])
            }
            return true
        }
        try await fixture.withSession { _ in
            let storage = StorageClient(fixture.client)
            let status = try await storage.storageStatus()
            XCTAssertNil(status)
            let missing = try await StorageResumeFixture.catalogQuery.load(using: storage)
            XCTAssertNil(missing)
            do {
                _ = try await storage.storageStatus()
                XCTFail("A refused projection must not appear empty")
            } catch ClientError.refused(403, "SCOPE_DENIED") {}
            XCTAssertEqual(reads.values, ["/v1/queries/storage_status", "/v1/queries/storage_missing_list", "/v1/queries/storage_status"])
        }
    }

    func testBackupAttentionRejectsReplacedLinkAndSignsExactFailure() async throws {
        let note = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == "/v1/queries/storage_status" {
                OwnerFixture.respond(reply, data: ["latest": StorageResumeFixture.failure(note.values.last ?? "note")])
                return true
            }
            guard request.path == "/v1/commands/backup_attention_dismiss" else { return false }
            guard service.verifiesCommand(request), request.fields["failure_id"] as? String == "failed",
                  Set(request.fields.keys) == ["failure_id"] else {
                OwnerFixture.refuseOwnerProof(reply)
                return true
            }
            reply.json(OwnerFixture.receipt(request.headers["checklist-command-id"] ?? "",
                                           data: ["failure_id": "failed", "dismissed": true]))
            return true
        }
        try await fixture.withSession { _ in
            let storage = StorageClient(fixture.client)
            let first = try await storage.storageStatus()
            let original = try XCTUnwrap(first?.attention)
            let link = StorageLink.note(project: "p", ticket: "t", id: "note")
            XCTAssertEqual(original.links.map(\.id), [.ticket(project: "p", id: "t"), .request(project: "p", id: "request"), link])
            try await original.verifyLink(link, using: storage)
            _ = note.add("replacement-note")
            do {
                try await original.verifyLink(link, using: storage)
                XCTFail("The old note address was replaced")
            } catch ClientError.stale {}
            let action = StorageAction()
            fixture.device.permit()
            await action.submitReviewed(using: storage) { try original.dismiss() }
            XCTAssertEqual(action.message, "The confirmed information changed. Reload and review it again.")
            XCTAssertTrue(fixture.requests("/v1/commands/backup_attention_dismiss").isEmpty)
            let updated = try await storage.storageStatus()
            fixture.device.permit()
            await action.submitReviewed(using: storage) { try XCTUnwrap(updated?.attention).dismiss() }
            XCTAssertEqual(action.message, "Completed")
            XCTAssertEqual(fixture.requests("/v1/commands/backup_attention_dismiss").count, 1)
        }
    }

    func testHistoricalCatalogFencesPageAndRetainsExactLossReceipt() async throws {
        let revision = Record<Int>()
        let query = StorageResumeFixture.catalogQuery
        let fixture = try OwnerFixture { request, reply, service in
            StorageResumeFixture.catalogRoute(request, reply, service, revision: revision.values.last ?? 1)
        }
        try await fixture.withSession { _ in
            let storage = StorageClient(fixture.client)
            let selected = try await query.load(using: storage)?.rows.first
            let original = try XCTUnwrap(selected)
            XCTAssertEqual(original.row.record, StorageResumeFixture.catalog)
            _ = revision.add(2)
            let action = StorageAction()
            fixture.device.permit()
            await action.submitReviewed(using: storage) { try original.settle() }
            XCTAssertEqual(action.message, "The confirmed information changed. Reload and review it again.")
            XCTAssertTrue(fixture.requests("/v1/commands/storage_missing_settle").isEmpty)
            let changed = try await query.load(using: storage)?.rows.first
            fixture.device.permit()
            await action.submitReviewed(using: storage) { try XCTUnwrap(changed).settle() }
            XCTAssertEqual(action.message, "Completed")
            XCTAssertEqual(action.result?.data["loss"]["last_known_sha256"].string, fixtureDigest)
            XCTAssertEqual(action.result?.data["loss"]["last_known_size"].integer, 4)
            XCTAssertEqual(fixture.requests("/v1/commands/storage_missing_settle").count, 1)
        }
    }

    func testIncompleteRetirementUsesReviewedDigestAndExactHistoricalPin() async throws {
        let digest = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            StorageResumeFixture.backupRoute(request, reply, service, digest: digest.values.last ?? fixtureDigest)
        }
        try await fixture.withSession { scope in
            let storage = StorageClient(fixture.client)
            let action = StorageAction()
            fixture.device.permit()
            await action.submitReviewed(using: storage) { try StorageIntent("backup_incomplete_preview") }
            let receipt = try XCTUnwrap(action.result?.data)
            let plan = try XCTUnwrap(BackupPlan(receipt, incomplete: true, latestVerified: "latest", scope: scope))
            XCTAssertEqual(plan.rows.filter(\.prune).map(\.id), [StorageResumeFixture.generation])
            XCTAssertEqual(plan.rows.first(where: { $0.id == "unrecorded" })?.keepReasons, ["exact_locator_unavailable"])
            let historical = try XCTUnwrap(plan.rows.first(where: \.historicalProtection))
            XCTAssertThrowsError(try historical.pin(set: false, retireHistoricalProtection: true, latestVerified: historical.id))
            let changedDigest = String(repeating: "b", count: 64)
            _ = digest.add(changedDigest)
            fixture.device.permit()
            await action.submitReviewed(using: storage) { try plan.apply() }
            XCTAssertEqual(action.message, "Refused or failed (BACKUP_PRUNE_PREVIEW_CHANGED).")
            XCTAssertEqual(fixture.requests("/v1/commands/backup_incomplete_retire").count, 1)
            fixture.device.permit()
            await action.submitReviewed(using: storage) { try StorageIntent("backup_incomplete_preview") }
            let fresh = try XCTUnwrap(action.result?.data)
            let authorized = try XCTUnwrap(BackupPlan(fresh, incomplete: true, latestVerified: "latest", scope: scope))
            XCTAssertEqual(authorized.digest, changedDigest)
            fixture.device.permit()
            await action.submitReviewed(using: storage) { try authorized.apply() }
            XCTAssertEqual(action.message, "Completed")
            XCTAssertEqual(fixture.requests("/v1/commands/backup_incomplete_retire").count, 2)
            fixture.device.permit()
            await action.submitReviewed(using: storage) {
                try historical.pin(set: false, retireHistoricalProtection: true, scope: scope, latestVerified: "latest")
            }
            XCTAssertEqual(action.message, "Completed")
            XCTAssertEqual(fixture.requests("/v1/commands/backup_pin").count, 1)
        }
    }

    func testIncompletePlanRejectsUntrackedOrProtectedCandidates() throws {
        let variants: [[String: Any]] = [
            ["backup_id": "arbitrary-folder"], ["state": "complete"], ["manifest_sha256": NSNull()],
            ["upgrade_protection": "prepared"], ["upgrade_protection": "historical"]
        ]
        for changed in variants {
            let eligible = StorageResumeFixture.eligible.merging(changed) { _, replacement in replacement }
            let plan = try wire(["preview_sha256": fixtureDigest, "prune_count": 1, "snapshots": [eligible]])
            XCTAssertNil(BackupPlan(plan, incomplete: true, latestVerified: nil))
        }
    }
}

private enum StorageResumeFixture {
    static let time = "2026-12-07T10:00:00.125Z"
    static let catalog = "backup-historical-catalog:fixture"
    static let path = "objects/backup-catalogs/fixture"
    static let generation = "00000000-0000-4000-8000-000000000018"
    static let catalogQuery = MissingStorageQuery(project: "p", historical: true, after: "resume")

    static var eligible: [String: Any] {
        ["backup_id": generation, "state": "incomplete", "revision": 2, "manifest_sha256": fixtureDigest,
         "upgrade_protection": NSNull(), "prune": true, "keep_reasons": []]
    }

    static func failure(_ note: String) -> [String: Any] {
        ["backup_id": "failed", "state": "incomplete", "failure_code": "NOT_FOUND",
         "project_id": "p", "task_id": "t", "request_id": "request", "note_id": note]
    }

    static func catalogRoute(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService,
                             revision: Int) -> Bool {
        let family = "historical_backup_catalog"
        let identity: [String: Any] = ["record_id": catalog, "family": family, "relative_path": path]
        var row = identity
        row["project_id"] = NSNull()
        row["revision"] = revision
        row["state"] = "unsettled"
        row["settlement_available"] = true
        if request.path == "/v1/queries/storage_missing_list" {
            guard request.query == "after=resume&include_global=true&project_id=p" else {
                reply.json(400, ["error": ["code": "WRONG_QUERY"]])
                return true
            }
            OwnerFixture.respond(reply, data: ["project_id": "p", "files": [row], "next_after": NSNull()])
            return true
        }
        guard request.path == "/v1/commands/storage_missing_settle" else { return false }
        guard request.fields["expected_revision"] as? Int == revision,
              request.fields["relative_path"] as? String == path, request.fields["record_id"] as? String == catalog,
              request.fields["family"] as? String == family, request.fields["project_id"] as? String == "p",
              request.fields.count == 5 else { OwnerFixture.refuseOwnerProof(reply); return true }
        row["state"] = "settled"
        row["settlement_available"] = false
        row["loss"] = identity.merging(["last_known_sha256": fixtureDigest, "last_known_size": 4, "found_at": time]) { a, _ in a }
        OwnerFixture.accept(request, using: service, reply, data: row)
        return true
    }

    static func backupRoute(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService,
                            digest: String) -> Bool {
        guard ["/v1/commands/backup_incomplete_preview", "/v1/commands/backup_incomplete_retire",
               "/v1/commands/backup_pin"].contains(request.path) else { return false }
        guard service.verifiesCommand(request), let id = request.headers["checklist-command-id"] else {
            OwnerFixture.refuseOwnerProof(reply)
            return true
        }
        switch request.path {
        case "/v1/commands/backup_incomplete_preview":
            let unrecorded: [String: Any] = ["backup_id": "unrecorded", "state": "incomplete", "prune": false,
                                             "keep_reasons": ["exact_locator_unavailable"]]
            let historical: [String: Any] = ["backup_id": "historical", "state": "complete", "prune": false,
                                             "keep_reasons": ["protected_upgrade"], "upgrade_protection": "historical"]
            reply.json(OwnerFixture.receipt(id, data: ["snapshots": [eligible, unrecorded, historical],
                                                       "preview_sha256": digest, "prune_count": 1]))
        case "/v1/commands/backup_incomplete_retire":
            guard let submitted = request.fields["preview_sha256"] as? String, request.fields.count == 1 else {
                OwnerFixture.refuseOwnerProof(reply)
                return true
            }
            if submitted == digest {
                reply.json(OwnerFixture.receipt(id, data: ["retired_count": 1]))
            } else {
                reply.json(412, OwnerFixture.receipt(id, data: [:], code: "BACKUP_PRUNE_PREVIEW_CHANGED"))
            }
        default:
            guard request.fields["backup_id"] as? String == "historical", request.fields["pinned"] as? Bool == false,
                  request.fields["retire_upgrade_protection"] as? Bool == true else {
                OwnerFixture.refuseOwnerProof(reply)
                return true
            }
            reply.json(OwnerFixture.receipt(id, data: ["backup_id": "historical", "pinned": false, "upgrade_protection": NSNull()]))
        }
        return true
    }
}
