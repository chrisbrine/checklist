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
    let purge = Record<Bool>()
    let days = Record<Int>()
    let threshold = Record<Int>()
    let budget = Record<Int>()
    let history = Record<String>()
    let previews = Record<String>()
    let replaceAt = Record<Int>()
    let receipt = Record<String>()
    let enqueued = Record<String>()

    var digest: String { String(repeating: changed.values.last == true ? "b" : "a", count: 64) }

    func route(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/queries/storage_status":
            let latest = ["state": "complete", "backup_id": "newest", "verified_at": "2026-12-07T12:00:00Z"]
            OwnerFixture.respond(reply, data: ["latest": latest, "managed_bytes": 200])
        case "/v1/queries/backup_retention_status", "/v1/queries/backup_retention_get":
            OwnerFixture.respond(reply, data: ["backup_keep_count": keep.values.last ?? 2])
        case "/v1/backups/" + backup:
            OwnerFixture.respond(reply, data: ["backup_id": backup, "status": "complete", "manifest_sha256": digest,
                                               "verified_at": "2026-12-06T12:00:00Z", "path": "/private/never"])
        case "/v1/projects/p/settings":
            let policy: [String: Any] = ["preset": "keep_originals", "large_original_bytes": threshold.values.last ?? 55,
                                         "retained_budget_bytes": budget.values.last ?? 9]
            let cleanup: [String: Any] = ["closed_days": days.values.last ?? 35, "closed_purge_enabled": purge.values.last ?? true]
            let rev = revision.values.last ?? 4
            let data: [String: Any] = ["id": "p", "revision": rev, "settings_revision": rev - 2,
                                       "ticket_cleanup": cleanup, "archive_storage": policy]
            reply.json(["data": data], headers: ["ETag": "\"\(rev)-\(digest)\""])
        case "/v1/queries/storage_missing_list":
            let row: [String: Any] = ["project_id": "p", "family": "managed", "record_id": "item", "revision": 1,
                                      "state": "unsettled", "relative_path": "private/never", "task_id": "t"]
            OwnerFixture.respond(reply, data: ["project_id": "p", "files": [row]])
        default:
            guard request.path.hasPrefix("/v1/commands/") else { return false }
            if request.method == "GET", let id = effects.values.last, request.path == "/v1/commands/" + id {
                let data = enqueued.values.contains(id) ? inventory() : recovered()
                reply.json(OwnerFixture.receipt(id, data: data), headers: ["Cache-Control": "no-store"])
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
        if request.path.hasSuffix("incomplete_preview"), !previews.values.isEmpty {
            enqueued.add(id)
            return reply.json(202, ["command_id": id, "command_outcome": "accepted", "operation_id": id])
        }
        let data = result(request)
        reply.json(OwnerFixture.receipt(id, data: data), headers: ["Cache-Control": "no-store"])
    }

    private func result(_ request: LoopbackHTTPS.Request) -> [String: Any] {
        var data: [String: Any] = [:]
        switch request.path {
        case "/v1/commands/backup_prune_preview", "/v1/commands/backup_incomplete_preview":
            data = inventory()
        case "/v1/commands/backup_pin":
            data = ["backup_id": backup, "pinned": false, "upgrade_protection": NSNull()]
        case "/v1/commands/backup_retention_set":
            let count = request.fields["backup_keep_count"] as? Int ?? -1
            keep.add(count)
            data = ["backup_keep_count": count]
        case "/v1/commands/archive_storage_settings", "/v1/commands/project_edit":
            updateProject(request)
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
        return data
    }

    private func updateProject(_ request: LoopbackHTTPS.Request) {
        if let archive = request.fields["archive_storage"] as? [String: Any] {
            threshold.add(archive["large_original_bytes"] as? Int ?? -1)
            budget.add(archive["retained_budget_bytes"] as? Int ?? -1)
        }
        if let cleanup = request.fields["ticket_cleanup"] as? [String: Any] {
            days.add(cleanup["closed_days"] as? Int ?? -1)
            purge.add(cleanup["closed_purge_enabled"] as? Bool ?? true)
        }
        revision.add((revision.values.last ?? 4) + 1)
    }

    private func inventory() -> [String: Any] {
        let state = history.values.last
        let index = previews.add(state ?? "regular")
        let replacement = replaceAt.values.last ?? Int.max
        let changed = replacement > 0 && index >= replacement
        var row: [String: Any] = ["backup_id": backup, "prune": state == nil, "state": state ?? "complete",
                                  "revision": 9, "manifest_sha256": digest, "keep_reasons": [], "upgrade_protection": NSNull()]
        if state != nil {
            row["keep_reasons"] = changed ? ["protected_upgrade", "owner_pinned"] : ["protected_upgrade"]
            row["upgrade_protection"] = "historical"
            if changed { row["revision"] = 10 }
            if replacement == 0 && index > 1 { row["revision"] = nil }
        }
        return ["snapshots": [row], "snapshot_count": 1, "prune_count": state == nil ? 1 : 0,
                "preview_sha256": String(repeating: "f", count: 64)]
    }

    private func recovered() -> [String: Any] {
        guard let kind = receipt.values.last else { return ["backup_keep_count": 3] }
        if kind == "managed" { return ["family": "managed", "record_id": "item", "state": "settled"] }
        if kind == "protected" { return ["backup_id": backup, "pinned": false, "upgrade_protection": "historical"] }
        if kind == "retired" { return ["backup_id": backup, "pinned": false, "upgrade_protection": NSNull()] }
        var loss: [String: Any] = ["family": "historical_backup_catalog", "record_id": "item", "relative_path": "private/item"]
        var data = loss
        data["state"] = "settled"
        data["revision"] = kind == "wrongRevision" ? 8 : 7
        data["settlement_available"] = false
        loss["last_known_sha256"] = digest
        loss["last_known_size"] = 1024
        loss["found_at"] = "2026-12-08T12:00:00Z"
        if kind == "wrongPath" { loss["relative_path"] = "private/other" }
        if kind != "missing" { data["loss"] = loss }
        return data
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
