import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceStorageAdmin

@MainActor
final class StorageDeskTests: XCTestCase {
    func testEmptyInstallationShowsHealthBackupAndRetentionWithoutProjectControls() async throws {
        let service = StorageService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let desk = StorageAdminDesk(client: fixture.client, projects: [], authorized: { true }, open: { _ in XCTFail() })
            defer { desk.end() }
            let snapshot = try await desk.read()
            for expected in ["Storage health", "create_backup", "edit_retention", "No projects available."] {
                XCTAssertTrue(snapshot.json.contains(expected), expected)
            }
            for unavailable in ["show_projects", "check_catalog", "select_project", "edit_cleanup"] {
                XCTAssertFalse(snapshot.json.contains(unavailable), unavailable)
            }
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testTicketLinkOpensExactJobsAndRefusesAnotherProjectsTicket() async throws {
        let project = Record<String>()
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/queries/cleanup_job_list":
                guard request.query == "project_id=p&task_id=t" else { return false }
                OwnerFixture.respond(reply, data: ["cleanup_jobs": [["id": "j", "project_id": "p", "task_id": "t"]]])
            case "/v1/projects/p/tickets/t":
                OwnerFixture.respond(reply, data: ["id": "t", "project_id": project.values.last ?? "p",
                                                   "title": "Archive me", "archived": true, "revision": 7])
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let desk = StorageAdminDesk(client: fixture.client, projects: [.init(id: "p", name: "Birch")],
                                        ticket: ("p", "t"), authorized: { true }, open: { _ in XCTFail() })
            let current = try await desk.read()
            XCTAssertTrue(current.json.contains("Archive me"))
            XCTAssertTrue(current.json.contains("undo_archive"))
            XCTAssertTrue(current.json.contains("select_job"))
            project.add("q")
            let changed = try await desk.read()
            XCTAssertFalse(changed.json.contains("undo_archive"))
            XCTAssertFalse(changed.json.contains("Archive me"))
            project.add("p")
            let restored = try await desk.propose("refresh")
            XCTAssertTrue(restored.json.contains("undo_archive"))
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testProjectExportSurvivesRefreshAndCancelledDestinationWithoutResending() async throws {
        let service = StorageService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let desk = StoragePrompts().desk(fixture.client, fixed: true)
            _ = try await desk.read()
            fixture.device.permit()
            let ready = try await desk.propose("export_project")
            XCTAssertTrue(ready.json.contains("save_export"))
            XCTAssertFalse(ready.json.contains("private"))
            let refreshed = try await desk.read()
            XCTAssertTrue(refreshed.json.contains("save_export"))
            let cancelled = try await desk.propose("save_export")
            XCTAssertTrue(cancelled.json.contains("cancelled"))
            XCTAssertTrue(cancelled.json.contains("save_export"))
            let returned = try await desk.propose("back")
            XCTAssertFalse(returned.json.contains("save_export"))
            XCTAssertEqual(service.effects.values.count, 1)
        }
    }

    func testInvalidInputStaysEditableAndApprovalRejectsChangedCount() async throws {
        let service = StorageService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let prompts = StoragePrompts(), desk = prompts.desk(fixture.client)
            _ = try await desk.read()
            let invalid = try await desk.draft("edit_retention", values: ["keep": "１２３４"])
            XCTAssertTrue(invalid.json.contains("refused"))
            let saved = try await desk.draft("edit_retention", values: ["keep": "35"])
            XCTAssertTrue(saved.json.contains("saved"))
            desk.end()
            let restored = try await desk.read()
            XCTAssertTrue(restored.json.contains("35"))
            prompts.onConfirm = { _ = service.keep.add(8) }
            let stale = try await desk.propose("save_retention")
            XCTAssertTrue(stale.json.contains("stale"))
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testLostReplyReconcilesAfterRestartNoSecondEffect() async throws {
        let service = StorageService()
        service.lost.add(true)
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let prompts = StoragePrompts(), desk = prompts.desk(fixture.client)
            _ = try await desk.read()
            _ = try await desk.draft("edit_retention", values: ["keep": "3"])
            fixture.device.permit()
            let pending = try await desk.propose("save_retention")
            XCTAssertTrue(pending.json.contains("check_operation"))
            _ = try await desk.propose("save_retention")
            XCTAssertEqual(service.effects.values.count, 1)
            desk.end()
            await fixture.client.close()
            let replacement = try await fixture.reopen()
            let stream = try await fixture.startStream(replacement)
            defer { stream.cancel() }
            service.keep.add(3)
            service.lost.add(false)
            try await recoverOnReconnect(replacement, expected: service.effects.values)
            let next = prompts.desk(replacement)
            let page = try await next.read()
            XCTAssertTrue(page.json.contains("check_operation"))
            let second = prompts.desk(replacement)
            let waiting = try await second.read()
            XCTAssertTrue(waiting.json.contains("check_operation"))
            let done = try await next.propose("check_operation")
            XCTAssertTrue(done.json.contains("recorded"))
            XCTAssertTrue(done.json.contains("Receipt"))
            XCTAssertEqual(service.effects.values.count, 1)
            let ids = try await replacement.pendingCommandIDs(includeSettledFeatures: true)
            XCTAssertTrue(ids.isEmpty)
            let refreshed = try await second.propose("check_operation")
            XCTAssertTrue(refreshed.json.contains("edit_retention"))
            XCTAssertFalse(refreshed.json.contains("check_operation"))
            XCTAssertFalse(refreshed.json.contains("Receipt"))
            let later = try await next.read()
            XCTAssertFalse(later.json.contains("Receipt"))
            _ = try await next.draft("edit_retention", values: ["keep": "4"])
            fixture.device.permit()
            let changed = try await next.propose("save_retention")
            XCTAssertTrue(changed.json.contains("recorded"))
            XCTAssertEqual(service.keep.values.last, 4)
            XCTAssertEqual(service.effects.values.count, 2)
            await replacement.close()
        }
    }

    private func recoverOnReconnect(_ client: ChecklistClient, expected: [String]) async throws {
        // Same non-media branch as the connection's pending receipt pass.
        for id in try await client.pendingCommandIDs(awaitingReceiptOnly: true) {
            _ = try await client.recoverCommand(id)
        }
        let normal = try await client.pendingCommandIDs()
        let awaiting = try await client.pendingCommandIDs(awaitingReceiptOnly: true, includeSettledFeatures: true)
        let retained = try await client.pendingCommandIDs(includeSettledFeatures: true)
        XCTAssertTrue(normal.isEmpty && awaiting.isEmpty)
        XCTAssertEqual(retained, expected)
    }

    func testCancelAndRevokedAccessHaveNoAdmission() async throws {
        let fixture = try OwnerFixture(route: StorageService().route)
        try await fixture.withSession { _ in
            let prompts = StoragePrompts(), desk = prompts.desk(fixture.client)
            prompts.agree = false
            _ = try await desk.read()
            let cancelled = try await desk.propose("create_backup")
            XCTAssertTrue(cancelled.json.contains("cancelled"))
            prompts.agree = true
            prompts.onConfirm = { prompts.active = false }
            do {
                _ = try await desk.propose("create_backup")
                XCTFail("Lost access")
            } catch { XCTAssertFalse(desk.authorized) }
            prompts.active = true
            do {
                _ = try await desk.propose("create_backup")
                XCTFail("The old offers must be gone")
            } catch { XCTAssertEqual(error as? ClientError, .stale) }
            desk.end()
            desk.end()
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }
}

extension StorageDeskTests {
    func testPruneUsesPreviewOnlyWithExactDigestAndNativeReview() async throws {
        let service = StorageService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let prompts = StoragePrompts(), desk = prompts.desk(fixture.client)
            fixture.device.permit(2)
            _ = try await desk.read()
            _ = try await desk.propose("apply_prune")
            XCTAssertTrue(service.effects.values.isEmpty)
            let plan = try await desk.propose("preview_prune")
            XCTAssertTrue(plan.json.contains("apply_prune"))
            _ = try await desk.propose("apply_prune")
            let post = try XCTUnwrap(fixture.requests("/v1/commands/backup_prune").first)
            XCTAssertEqual(post.fields["preview_sha256"] as? String, String(repeating: "f", count: 64))
            XCTAssertEqual(Set(post.fields.keys), ["preview_sha256"])
            XCTAssertTrue(prompts.prompts.last?.contains(service.backup) == true)
            _ = try await desk.propose("apply_prune")
            XCTAssertEqual(service.effects.values.count, 2)
        }
    }

    func testRestoreAndManifestChange() async throws {
        for changed in [true, false] {
            let service = StorageService()
            let fixture = try OwnerFixture(route: service.route)
            try await fixture.withSession { _ in
                let prompts = StoragePrompts(), desk = prompts.desk(fixture.client)
                fixture.device.permit(3)
                _ = try await desk.read()
                let plan = try await desk.propose("preview_prune")
                let detail = try await desk.draft("select_backup", values: ["ref": firstRef(plan)])
                XCTAssertFalse(detail.json.contains("private"))
                let preview = try await desk.propose("preview_restore")
                XCTAssertTrue(preview.json.contains("prepare_restore"))
                prompts.onConfirm = { _ = service.changed.add(changed) }
                let result = try await desk.propose("prepare_restore")
                let posts = fixture.requests("/v1/commands/restore_create")
                if changed {
                    XCTAssertTrue(result.json.contains("stale"))
                    XCTAssertTrue(posts.isEmpty)
                } else {
                    XCTAssertEqual(posts.first?.fields["manifest_sha256"] as? String, service.digest)
                    XCTAssertEqual(posts.first?.fields["backup_id"] as? String, service.backup)
                    XCTAssertTrue(result.json.contains("isolated"))
                }
            }
        }
    }

    func testProjectRevisionAndMissingSelection() async throws {
        let service = StorageService()
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let desk = StoragePrompts().desk(fixture.client, fixed: true)
            let initial = try await desk.read()
            XCTAssertFalse(initial.json.contains("create_backup"))
            _ = try await desk.draft("edit_cleanup", values: ["days": "10", "purge": "false", "done": "true"])
            service.revision.add(5)
            let refused = try await desk.propose("save_cleanup")
            XCTAssertTrue(refused.json.contains("stale"))
            XCTAssertTrue(service.effects.values.isEmpty)
            _ = try await desk.read()
            let files = try await desk.propose("check_files")
            let record = try await desk.draft("select_missing", values: ["ref": firstRef(files)])
            XCTAssertFalse(record.json.contains("private"))
            fixture.device.permit()
            let result = try await desk.propose("record_missing")
            XCTAssertFalse(result.json.contains("private"))
            let sent = try XCTUnwrap(fixture.requests("/v1/commands/storage_missing_settle").first)
            XCTAssertEqual(sent.fields["relative_path"] as? String, "private/never")
        }
    }

    func testOlderPinnedCopyRefusesChangedInventoryBeforeAdmissionAndAtSigning() async throws {
        for state in ["complete", "incomplete"] {
            for change in [0, 2, 3, 4] {
                try await verifyHistoricalPin(state, changeAt: change)
            }
        }
    }

    private func verifyHistoricalPin(_ state: String, changeAt: Int) async throws {
        let service = StorageService()
        service.history.add(state)
        service.replaceAt.add(changeAt)
        let fixture = try OwnerFixture(route: service.route)
        try await fixture.withSession { _ in
            let desk = StoragePrompts().desk(fixture.client)
            fixture.device.permit(4)
            _ = try await desk.read()
            let preview = try await desk.propose(state == "complete" ? "preview_prune" : "preview_incomplete")
            let details = try await desk.draft("select_backup", values: ["ref": firstRef(preview)])
            XCTAssertTrue(details.json.contains("retire_protection"))
            let answer = try await desk.propose("retire_protection")
            let sends = fixture.requests("/v1/commands/backup_pin")
            XCTAssertEqual(service.previews.values.count, changeAt == 0 ? 2 : min(changeAt, 3))
            XCTAssertEqual(service.enqueued.values.isEmpty, state == "complete")
            XCTAssertEqual(sends.count, changeAt == 4 ? 1 : 0)
            if let used = sends.first { XCTAssertFalse(fixture.service.verifiesCommand(used)) }
            XCTAssertTrue(answer.json.contains(changeAt == 4 ? "recorded" : "stale"))
            let ids = try await fixture.client.pendingCommandIDs(includeSettledFeatures: true)
            XCTAssertTrue(ids.isEmpty)
        }
    }

    private func firstRef(_ page: AdminSnapshot) throws -> String {
        let payload = try JSONDecoder().decode(WatchValue.self, from: Data(page.json.utf8))
        let groups = payload["display"]["groups"].array
        return try XCTUnwrap(groups.flatMap { $0["rows"].array }.first?["ref"].string)
    }
}
