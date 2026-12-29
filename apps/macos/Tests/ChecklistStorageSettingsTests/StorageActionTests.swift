import ChecklistTestFixtures
import ChecklistOwner
@testable import ChecklistPreferences
@testable import ChecklistTransport
import XCTest

@MainActor
final class StorageActionTests: XCTestCase {
    func testConcurrentProjectStorageContextsKeepBothReads() async throws {
        let pending = Record<LoopbackHTTPS.Reply>()
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/queries/managed_objects_list" else { return false }
            if pending.add(reply) == 2 {
                for response in pending.values {
                    response.json(["data": ["revision": 4]], headers: ["Cache-Control": "no-store"])
                }
            }
            return true
        }
        try await fixture.withSession { _ in
            let first = StorageClient(fixture.client)
            let second = StorageClient(fixture.client)
            async let left = first.read("managed_objects_list", project: "p")
            async let right = second.read("managed_objects_list", project: "p")
            let revisions = try await [left["revision"].integer, right["revision"].integer]
            XCTAssertEqual(revisions, [4, 4])
        }
    }

    func testCanceledConfirmationSendsNothingAndQueuedBackupChecksOriginalReceipt() async throws {
        let operation = UUID().uuidString.lowercased()
        let commands = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == "/v1/commands/backup_create" {
                guard service.verifiesCommand(request), let command = request.headers["checklist-command-id"] else {
                    OwnerFixture.refuseOwnerProof(reply)
                    return true
                }
                _ = commands.add(command)
                reply.json(202, ["command_id": command, "command_outcome": "accepted", "operation_id": operation,
                                 "data": ["id": operation, "state": "queued"]])
                return true
            }
            if let command = commands.values.last, request.path == "/v1/commands/" + command {
                reply.json(["command_id": command, "command_outcome": "succeeded", "operation_id": operation,
                            "data": ["backup_id": operation, "manifest_sha256": fixtureDigest]])
                return true
            }
            if request.path == "/v1/backups/" + operation {
                OwnerFixture.respond(reply, data: ["backup_id": operation, "manifest_sha256": fixtureDigest,
                                                   "status": "complete", "verified_at": "2026-12-06T12:00:00Z"])
                return true
            }
            return false
        }
        try await withStorageSession(fixture) {
            let action = StorageAction()
            let storage = StorageClient(fixture.client)
            action.ask("Create backup?", "Fixture") { try StorageIntent("backup_create") }
            action.confirmation = nil
            XCTAssertTrue(fixture.requests("/v1/commands/backup_create").isEmpty)
            action.ask("Create backup?", "Fixture") { try StorageIntent("backup_create") }
            fixture.device.permit()
            await action.submit(try XCTUnwrap(action.confirmation), using: storage)
            XCTAssertEqual(action.message, "Queued")
            XCTAssertEqual(action.result?.operation, operation)
            XCTAssertEqual(action.pendingCommand, commands.values.first)
            await action.check(using: storage)
            XCTAssertEqual(action.message, "Completed")
            XCTAssertFalse(action.result?.pending ?? true)
            XCTAssertEqual(action.result?.data["manifest_sha256"].string, fixtureDigest)
            XCTAssertNil(action.pendingCommand)
            XCTAssertEqual(commands.values.count, 1)
        }
    }

    func testChangedConfirmationDoesNotAcknowledgeAnEarlierCommand() async throws {
        let operation = UUID().uuidString.lowercased()
        let commands = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == "/v1/commands/backup_retention_set" {
                guard service.verifiesCommand(request), let id = request.headers["checklist-command-id"] else { return false }
                _ = commands.add(id)
                reply.json(202, ["command_id": id, "command_outcome": "accepted", "operation_id": operation])
                return true
            }
            if let id = commands.values.first, request.path == "/v1/commands/" + id {
                reply.json(OwnerFixture.receipt(id, data: ["backup_keep_count": 3]))
                return true
            }
            return false
        }
        try await withStorageSession(fixture) {
            let client = StorageClient(fixture.client)
            let original = StorageAction()
            let reopened = StorageAction()
            fixture.device.permit()
            await original.submit(try retention(3, for: original), using: client)
            await reopened.submit(try retention(5, for: reopened), using: client)
            XCTAssertEqual(reopened.pendingCommand, original.pendingCommand)
            XCTAssertTrue(reopened.previousCommand)
            XCTAssertNil(reopened.result)
            await reopened.check(using: client)
            XCTAssertEqual(reopened.message, "Previous change: Completed")
            XCTAssertNil(reopened.result)
            XCTAssertNil(reopened.pendingCommand)
            XCTAssertEqual(commands.values.count, 1)
        }
    }

    private func retention(_ count: Int64, for action: StorageAction) throws -> StorageAction.Confirmation {
        action.ask("Save retention?", "Fixture") {
            try StorageIntent("backup_retention_set", fields: ["backup_keep_count": .integer(count)])
        }
        return try XCTUnwrap(action.confirmation)
    }

    func testMissingReceiptCanRetryTheSameSignedCommand() async throws {
        let commands = Record<String>()
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == "/v1/commands/backup_retention_set" {
                guard service.verifiesCommand(request), let id = request.headers["checklist-command-id"] else { return false }
                if commands.add(id) == 1 {
                    reply.send(200)
                } else {
                    reply.json(OwnerFixture.receipt(id, data: ["backup_keep_count": 4]))
                }
                return true
            }
            if let id = commands.values.first, request.path == "/v1/commands/" + id {
                reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
                return true
            }
            return false
        }
        try await withStorageSession(fixture) {
            let storage = StorageClient(fixture.client)
            let action = StorageAction()
            fixture.device.permit(2)
            await action.submit(try retention(4, for: action), using: storage)
            XCTAssertEqual(action.pendingCommand, commands.values.first)
            XCTAssertFalse(action.canRetry)
            await action.check(using: storage)
            XCTAssertTrue(action.canRetry)
            await action.retry(using: storage)
            XCTAssertEqual(action.message, "Completed")
            XCTAssertNil(action.pendingCommand)
            XCTAssertEqual(commands.values.count, 2)
            XCTAssertEqual(Set(commands.values).count, 1)
        }
    }

    func testReviewedRestoreSignsExactBackupManifest() async throws {
        let backup = UUID().uuidString.lowercased()
        let operation = UUID().uuidString.lowercased()
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == "/v1/backups/" + backup {
                OwnerFixture.respond(reply, data: ["backup_id": backup, "manifest_sha256": fixtureDigest])
                return true
            }
            guard request.path == "/v1/commands/restore_create", service.verifiesCommand(request),
                  let id = request.headers["checklist-command-id"] else { return false }
            reply.json(202, ["command_id": id, "command_outcome": "accepted", "operation_id": operation])
            return true
        }
        try await withStorageSession(fixture) {
            let data = try wire(["backup_id": backup, "manifest_sha256": fixtureDigest,
                                 "state": "complete", "existing_store_preserved": true])
            let preview = try XCTUnwrap(BackupRestorePreview(data, backup: backup, digest: fixtureDigest))
            let action = StorageAction()
            fixture.device.permit()
            await action.submitReviewed(using: StorageClient(fixture.client)) { try preview.prepare() }
            let write = try XCTUnwrap(fixture.requests("/v1/commands/restore_create").first)
            XCTAssertEqual(write.fields["backup_id"] as? String, backup)
            XCTAssertEqual(write.fields["manifest_sha256"] as? String, fixtureDigest)
            XCTAssertEqual(fixture.requests("/v1/backups/" + backup).count, 2)
            XCTAssertEqual(action.result?.operation, operation)
        }
    }

    func testRefusalDisplaysServerCodeWithoutPendingState() async throws {
        let fixture = try OwnerFixture { request, reply, service in
            guard request.path == "/v1/commands/backup_create" else { return false }
            guard service.verifiesCommand(request), let id = request.headers["checklist-command-id"] else {
                OwnerFixture.refuseOwnerProof(reply)
                return true
            }
            reply.json(409, OwnerFixture.receipt(id, data: [:], code: "BACKUP_LOCKED"))
            return true
        }
        try await withStorageSession(fixture) {
            let action = StorageAction()
            action.ask("Create backup?", "Fixture") { try StorageIntent("backup_create") }
            fixture.device.permit()
            await action.submit(try XCTUnwrap(action.confirmation), using: StorageClient(fixture.client))
            XCTAssertEqual(action.message, "Refused or failed (BACKUP_LOCKED).")
            XCTAssertNil(action.pendingCommand)
        }
    }

    private func withStorageSession(_ fixture: OwnerFixture, run: () async throws -> Void) async throws {
        defer { fixture.server.close() }
        _ = try await fixture.client.probe()
        fixture.device.permit()
        try await fixture.client.pair(approvalID: fixture.service.approval, code: fixture.service.code,
                                      confirmedServerID: fixture.service.serverID)
        let stream = try await fixture.startStream(fixture.client)
        defer { stream.cancel() }
        try await run()
        stream.cancel()
        await fixture.client.close()
        _ = await stream.result
    }
}
