@testable import ChecklistMedia
@testable import ChecklistPreferences
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
import Foundation
import XCTest

@MainActor
final class AdminReconciliationTests: XCTestCase {
    func testStorageChangedRevisionRefusesRetentionRestoreAndArchiveJobBeforeSigning() async throws {
        let backupID = UUID().uuidString.lowercased()
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/queries/backup_retention_get": OwnerFixture.respond(reply, data: ["backup_keep_count": 7])
            case "/v1/backups/" + backupID:
                OwnerFixture.respond(reply, data: ["backup_id": backupID, "manifest_sha256": String(repeating: "e", count: 64)])
            case "/v1/queries/cleanup_job_get":
                OwnerFixture.respond(reply, data: ["id": "job-1", "project_id": "p", "task_id": "t-1",
                                                   "revision": 4, "state": "suspended", "can_cancel_remaining": true])
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let storage = StorageClient(fixture.client), action = StorageAction()
            let staleMessage = "The confirmed information changed. Reload and review it again."
            await action.submitReviewed(using: storage) { try .retention(keep: 3, previous: 5) }
            XCTAssertEqual(action.message, staleMessage)
            let restore = try XCTUnwrap(BackupRestorePreview(try wire([
                "backup_id": backupID, "manifest_sha256": fixtureDigest, "state": "complete", "existing_store_preserved": true
            ]), backup: backupID, digest: fixtureDigest))
            await action.submitReviewed(using: storage) { try restore.prepare() }
            XCTAssertEqual(action.message, staleMessage)
            let oldJob = try wire(["id": "job-1", "project_id": "p", "task_id": "t-1", "revision": 3, "state": "suspended", "can_cancel_remaining": true])
            await action.submitReviewed(using: storage) { try TicketStorageIntent.job(project: "p", ticket: "t-1", observed: oldJob, retry: true) }
            XCTAssertEqual(action.message, staleMessage)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testStorageLostReplyReconcilesSingleAdmissionOnCommitAndRetry() async throws {
        let loss = LostReply(media: false)
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == "/v1/projects/p/tickets/t-1" {
                OwnerFixture.respond(reply, data: ["id": "t-1", "archived": true, "revision": 8])
                return true
            }
            return loss.handle(request, reply, service)
        }
        try await fixture.withSession { scope in
            let storage = StorageClient(fixture.client), pruneAction = StorageAction(), undoAction = StorageAction()
            let plan = try XCTUnwrap(BackupPlan(try wire([
                "preview_sha256": fixtureDigest, "prune_count": 1,
                "snapshots": [["backup_id": "old-1", "state": "complete", "prune": true, "keep_reasons": []]]
            ]), incomplete: false, latestVerified: "latest-1", scope: scope))
            fixture.device.permit()
            await pruneAction.submitReviewed(using: storage) { try plan.apply() }
            XCTAssertEqual(pruneAction.pendingCommand, try XCTUnwrap(loss.committed.values.first))
            await pruneAction.check(using: storage)
            XCTAssertEqual(pruneAction.message, "Completed")
            XCTAssertNil(pruneAction.pendingCommand)
            XCTAssertEqual(pruneAction.result?.data["pruned_count"], .integer(1))
            let post = try XCTUnwrap(fixture.requests("/v1/commands/backup_prune").first)
            XCTAssertEqual(post.fields["preview_sha256"] as? String, fixtureDigest)
            XCTAssertEqual(Set(post.fields.keys), ["preview_sha256"])

            fixture.device.permit(2)
            await undoAction.submitReviewed(using: storage) {
                try TicketStorageIntent.undo(project: "p", ticket: "t-1", observed: try wire(["id": "t-1", "archived": true, "revision": 8]))
            }
            await undoAction.check(using: storage)
            XCTAssertTrue(undoAction.canRetry)
            await undoAction.retry(using: storage)
            XCTAssertEqual(undoAction.message, "Completed")
            XCTAssertNil(undoAction.pendingCommand)
            try loss.assertRetry(in: fixture, method: "task_archive")
            XCTAssertEqual(fixture.requests("/v1/commands/task_archive").first?.fields["undo"] as? Bool, true)
        }
    }

    func testMediaChangedRevisionRefusesStarterClosureAndClosedSendForm() async throws {
        let phase = Record<String>()
        let fixture = try OwnerFixture { request, reply, _ in
            Self.mediaRevisionDrift(request, reply, phase: phase.values.last ?? "open-v6")
        }
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p"), status = MediaCommandState()
            let loadedStarter = try await MediaStarterObservation.read(using: api)
            let loadedClosure = try await MediaRoundClosure.read("round-1", using: api)
            let starterObs = try XCTUnwrap(loadedStarter), closure = try XCTUnwrap(loadedClosure)
            phase.add("open-v7")
            _ = await status.send(starterObs.command(.generic, title: "Docs", using: api), using: api)
            XCTAssertEqual(status.issue, WatchIssue.stale.title)
            _ = await status.send(try closure.command(using: api), using: api)
            XCTAssertEqual(status.issue, WatchIssue.stale.title)
            XCTAssertFalse(status.hasPending)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)

            phase.add("closed")
            let workspace = MediaWorkspace(project: "p", client: fixture.client,
                                           configuration: ProjectMediaConfiguration(types: []), openTicket: { _ in })
            do { _ = try await workspace.form(.send, round: "round-1", item: nil, done: {}); XCTFail("Closed round must refuse send") }
            catch { XCTAssertEqual(error as? WatchIssue, .changed) }
        }
    }

    func testMediaLostReplyReconcilesSingleAdmissionOnSendResultAndSuccessor() async throws {
        let loss = LostReply(media: true)
        let fixture = try OwnerFixture { request, reply, service in loss.handle(request, reply, service) }
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p"), sendState = MediaCommandState(), succState = MediaCommandState()
            let fence = try MediaRoundFence(header: wire([
                "id": "round-1", "revision": 8, "observed_context_token": "ctx-8", "manifest": ["id": "man-8", "digest": fixtureDigest]
            ]))
            let sendCmd = try MediaCommand(title: "Send result", method: "media_round_send_result", subject: "round-1", fields: fence.revision())
            fixture.device.permit()
            _ = await sendState.send(sendCmd, using: api)
            XCTAssertTrue(sendState.hasPending)
            let recovered = await sendState.recover(using: api, retry: false)
            XCTAssertEqual(recovered?["sends"].array.first?["delivery_state"].string, "saved_for_pickup")
            XCTAssertFalse(sendState.hasPending)

            var next = try fence.manifest(idKey: "source_round_id")
            next["title"] = .string("Round 2")
            next["items"] = .array([.object(["item_id": .string("i-1"), "carry_decision_id": .string("d-1")])])
            let succCmd = MediaCommand(title: "Create successor", method: "media_round_successor", subject: "round-1", fields: next)
            fixture.device.permit(2)
            _ = await succState.send(succCmd, using: api)
            XCTAssertTrue(succState.hasPending)
            _ = await succState.recover(using: api, retry: false)
            XCTAssertTrue(succState.hasPending)
            let retriedSucc = await succState.recover(using: api, retry: true)
            XCTAssertEqual(retriedSucc?["id"].string, "round-2")
            XCTAssertFalse(succState.hasPending)
            try loss.assertRetry(in: fixture, method: "media_round_successor")
        }
    }

    nonisolated private static func mediaRevisionDrift(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, phase: String) -> Bool {
        if request.path == "/v1/queries/media_navigation" {
            let rev = phase == "open-v6" ? 4 : 5
            OwnerFixture.respond(reply, data: ["revision": rev, "types": []])
            return true
        }
        guard request.path == "/v1/queries/media_round_header" else { return false }
        OwnerFixture.respond(reply, data: [
            "id": "round-1", "project_id": "p", "state": phase == "closed" ? "closed" : "open",
            "revision": phase == "open-v6" ? 6 : 7, "observed_context_token": "ctx-6", "manifest": ["id": "man-1", "digest": fixtureDigest],
            "closure_readiness": ["pending": 0, "stale": 0, "missing_follow_up": 0], "closure_readiness_blockers": []
        ])
        return true
    }
}

/// Each session loses one reply after commit, then one before commit.
private struct LostReply: Sendable {
    let media: Bool
    let committed = Record<String>()
    let missing = Record<String>()

    func handle(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        if let id = committed.values.first, request.path == "/v1/commands/" + id {
            let data: [String: Any] = media
                ? ["sends": [["task_id": "t-1", "delivery_state": "saved_for_pickup"]]] : ["pruned_count": 1]
            reply.json(OwnerFixture.receipt(id, data: data))
            return true
        }
        if let id = missing.values.first, request.path == "/v1/commands/" + id {
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
            return true
        }
        guard let id = request.headers["checklist-command-id"],
              service.verifiesCommand(request, projectIDInBody: request.path != "/v1/commands/backup_prune") else { return false }
        switch request.path {
        case "/v1/commands/backup_prune", "/v1/commands/media_round_send_result":
            committed.add(id)
            reply.send(200)
        case "/v1/commands/task_archive", "/v1/commands/media_round_successor":
            let data: [String: Any] = request.path.hasSuffix("task_archive") ? ["id": "t-1", "archived": false] : ["id": "round-2", "state": "draft"]
            if missing.add(id) == 1 { reply.send(200) }
            else { reply.json(OwnerFixture.receipt(id, data: data)) }
        default: return false
        }
        return true
    }

    func assertRetry(in fixture: OwnerFixture, method: String) throws {
        let posts = fixture.requests("/v1/commands/" + method)
        let first = try XCTUnwrap(posts.first), retry = try XCTUnwrap(posts.last)
        XCTAssertEqual(committed.values.count, 1)
        XCTAssertEqual(posts.count, 2)
        XCTAssertEqual(Set(missing.values).count, 1)
        let id = try XCTUnwrap(missing.values.first)
        XCTAssertEqual(fixture.requests("/v1/commands/" + id).count, 2)
        XCTAssertEqual(first.body, retry.body)
        let admission = try XCTUnwrap(first.headers["checklist-command-admission"])
        XCTAssertTrue(admission == retry.headers["checklist-command-admission"])
        XCTAssertNotEqual(first.headers["checklist-challenge-id"], retry.headers["checklist-challenge-id"])
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 2)
    }
}
