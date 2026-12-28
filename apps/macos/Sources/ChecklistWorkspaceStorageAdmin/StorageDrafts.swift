import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

struct StorageEditor {
    let current: [String: String]
    var stored: Data?
}

private struct StorageDraft: Codable, Sendable {
    var generation = UUID()
    let baseline: [String: String]
    let edits: [String: String]
    var submitted: Data?

    static func sameEdit(_ lhs: Data?, _ rhs: Data?) -> Bool {
        if lhs == rhs { return true }
        guard let lhs, let rhs, let old = try? JSONDecoder().decode(Self.self, from: lhs),
              let marked = try? JSONDecoder().decode(Self.self, from: rhs) else { return false }
        return old.generation == marked.generation
    }

    func applying(to section: StorageGroup) -> StorageGroup {
        var group = section
        var keys = Set(edits.keys)
        if section.editor == "edit_archive" {
            ArchiveDraftSize.restore(baseline: baseline, edits: edits, into: &group)
            keys.subtract(["unit", "threshold", "budget"])
        }
        for key in keys.sorted() {
            guard let value = edits[key], let current = section.values[key], current != value else { continue }
            if baseline[key] != current {
                group.add("Current " + key.storageLabel, current)
                group.tone = "warning"
            }
            group.values[key] = value
        }
        if group.values != section.values {
            let notice = group.tone == "warning" ? "Review your draft against the current values." : "Draft restored."
            group.detail = [notice, section.detail].compactMap { $0 }.joined(separator: " ")
        }
        return group
    }
}

private extension DraftScope {
    var storageEditor: DraftScope? {
        let editor: String
        switch form {
        case "backup_retention_set": editor = "edit_retention"
        case "project_edit:ticket_cleanup": editor = "edit_cleanup"
        case "archive_storage_settings:archive_storage": editor = "edit_archive"
        default: return nil
        }
        return DraftScope(projectID: projectID, form: "storage.shared." + editor)
    }
}

extension StorageVisit {
    private func target(_ name: String) throws -> DraftScope {
        let id = name == "edit_retention" ? nil : try projectKey()
        return .init(projectID: id, form: "storage.shared." + name)
    }

    func restored(_ section: StorageGroup) async throws -> StorageGroup {
        guard let scope, let name = section.editor else { throw ClientError.stale }
        let target = try target(name)
        let data = try await client.draftSnapshot(target, in: scope).data
        try await validate()
        editors[target] = StorageEditor(current: section.values, stored: data)
        guard let data, let draft = try? JSONDecoder().decode(StorageDraft.self, from: data),
              draft.edits.allSatisfy({ validField($0.key, $0.value) }) else { return section }
        return draft.applying(to: section)
    }

    func saveDraft(_ name: String, values: [String: String]) async throws -> AdminSnapshot {
        let target = try target(name)
        guard let scope, var editor = editors[target],
              let index = page.display.groups.firstIndex(where: { $0.editor == name }),
              values.allSatisfy({ validField($0.key, $0.value) }) else { throw ClientError.invalidRequest }
        let edits = values.filter { editor.current[$0.key] != $0.value }
        let draft = StorageDraft(baseline: editor.current, edits: edits)
        let data = edits.isEmpty ? nil : try JSONEncoder().encode(draft)
        try await client.replaceStorageDraft(target, in: scope, matching: editor.stored, with: data)
        try await validate()
        editor.stored = data
        editors[target] = editor
        page.display.groups[index].values = values
        return try page.snapshot(.saved)
    }

    // Keep the native feature digest in the submitted draft only. A newer
    // edit receives a new unsubmitted record even if it has the same values.
    func markSubmitted(_ feature: CommandFeature) async throws {
        guard let target = feature.scope.storageEditor else { return }
        guard let scope, var editor = editors[target] else { throw ClientError.stale }
        guard let stored = editor.stored else { return }
        var draft = try JSONDecoder().decode(StorageDraft.self, from: stored)
        draft.submitted = feature.content
        let marked = try JSONEncoder().encode(draft)
        try await client.replaceStorageDraft(target, in: scope, matching: stored, with: marked)
        editor.stored = marked
        editors[target] = editor
    }
}

extension ChecklistClient {
    fileprivate func replaceStorageDraft(_ target: DraftScope, in scope: InstallationScope, matching old: Data?, with new: Data?) throws {
        guard try currentScope() == scope else { throw ClientError.stale }
        try updateDraft(target) { existing in
            guard StorageDraft.sameEdit(old, existing) else { throw ClientError.stale }
            return new
        }
    }

    // The exact feature check and both removals run in one client actor turn.
    // Another visit must not clear the draft of a replacement with equal content.
    func retireStorageCommand(_ id: String, feature: CommandFeature, in scope: InstallationScope, clearDraft: Bool) throws {
        guard try currentScope() == scope, let current = try featureCommand(for: feature.scope),
              current.id.opaqueID == id.opaqueID, current.content == feature.content else { throw ClientError.stale }
        try retireFeature(feature.scope, commandID: id)
        guard clearDraft, let target = feature.scope.storageEditor, let content = feature.content,
              let data = try draft(for: target),
              let stored = try? JSONDecoder().decode(StorageDraft.self, from: data), stored.submitted == content else { return }
        try storeDraft(nil, at: target, in: scope)
    }
}
