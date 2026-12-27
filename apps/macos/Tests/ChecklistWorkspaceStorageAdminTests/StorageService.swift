import ChecklistPreferences
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceStorageAdmin

final class StorageService: Sendable {
    let keep = Record<Int>()
    let lost = Record<Bool>()
    let backup = UUID().uuidString.lowercased()
    let changed = Record<Bool>()
    let effects = Record<String>()
    let revision = Record<Int>()

    var digest: String { String(repeating: changed.values.last == true ? "b" : "a", count: 64) }

    func route(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/queries/storage_status":
            OwnerFixture.respond(reply, data: ["latest": ["state": "complete"], "managed_bytes": 200])
        case "/v1/queries/backup_retention_status", "/v1/queries/backup_retention_get":
            OwnerFixture.respond(reply, data: ["backup_keep_count": keep.values.last ?? 2])
        case "/v1/backups/" + backup:
            OwnerFixture.respond(reply, data: ["backup_id": backup, "status": "complete", "manifest_sha256": digest,
                                               "verified_at": "2026-12-06T12:00:00Z", "path": "/private/never"])
        case "/v1/projects/p/settings":
            let policy: [String: Any] = ["preset": "keep_originals", "large_original_bytes": 55, "retained_budget_bytes": 9]
            let data: [String: Any] = ["id": "p", "revision": revision.values.last ?? 4, "settings_revision": 2,
                                       "ticket_cleanup": ["closed_days": 35], "archive_storage": policy]
            reply.json(["data": data], headers: ["ETag": "\"settings\"", "Cache-Control": "no-store"])
        case "/v1/queries/storage_missing_list":
            let row: [String: Any] = ["project_id": "p", "family": "managed", "record_id": "item", "revision": 1,
                                      "state": "unsettled", "relative_path": "private/never", "task_id": "t"]
            OwnerFixture.respond(reply, data: ["project_id": "p", "files": [row]])
        default:
            guard request.path.hasPrefix("/v1/commands/") else { return false }
            if request.method == "GET", let id = effects.values.first, request.path == "/v1/commands/" + id {
                reply.json(OwnerFixture.receipt(id, data: ["backup_keep_count": 3]), headers: ["Cache-Control": "no-store"])
            } else { commit(request, reply, service) }
        }
        return true
    }

    private func commit(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) {
        let project = request.fields["project_id"] != nil
        guard let id = request.headers["checklist-command-id"], service.verifiesCommand(request, projectIDInBody: project)
        else { return OwnerFixture.refuseOwnerProof(reply) }
        effects.add(id)
        if lost.values.last == true { return reply.end() }
        var data: [String: Any] = [:]
        switch request.path {
        case "/v1/commands/backup_prune_preview":
            let row: [String: Any] = ["backup_id": backup, "prune": true, "state": "complete",
                                      "revision": 9, "manifest_sha256": digest, "keep_reasons": []]
            data = ["snapshots": [row], "snapshot_count": 1, "prune_count": 1, "preview_sha256": String(repeating: "f", count: 64)]
        case "/v1/commands/restore_preview":
            data = ["state": "complete", "backup_id": backup, "existing_store_preserved": true, "manifest_sha256": digest]
        case "/v1/commands/restore_create":
            data = ["dispatch": "quarantined", "restore_id": "isolated", "backup_id": backup,
                    "existing_store_preserved": true, "manifest_sha256": digest]
        case "/v1/commands/storage_missing_settle":
            data = ["state": "settled", "record_id": "item", "family": "managed", "relative_path": "private/never"]
        case "/v1/commands/export_project":
            data = ["format": "checklist-project", "project": ["id": "p", "name": "private project document"]]
        default: break
        }
        reply.json(OwnerFixture.receipt(id, data: data), headers: ["Cache-Control": "no-store"])
    }
}

@MainActor
final class StoragePrompts {
    var active = true
    var agree = true
    var prompts: [String] = []
    var onConfirm = {}
    var links: [StorageLink] = []

    func desk(_ client: ChecklistClient, fixed: Bool = false) -> StorageAdminDesk {
        let desk = StorageAdminDesk(client: client, projects: [.init(id: "p", name: "Birch")],
                                    projectID: fixed ? "p" : nil, authorized: { self.active }, open: { self.links.append($0) })
        desk.dialogs.confirm = { change in
            self.prompts.append(change.detail + (change.review ?? ""))
            self.onConfirm()
            return self.agree
        }
        desk.dialogs.destination = { _ in nil }
        return desk
    }
}
