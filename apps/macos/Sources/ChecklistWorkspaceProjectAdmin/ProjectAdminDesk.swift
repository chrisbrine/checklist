import ChecklistOwner
import ChecklistProjectSettings
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

@MainActor
package final class ProjectAdminDesk: AdminDesk {
    package let area = AdminArea.settings
    package var projectID: String? { id }
    package var authorized: Bool { !id.isEmpty && permitted() }

    let id: String
    let client: ChecklistClient
    let refresh: @MainActor () -> Void
    private let permitted: @MainActor () -> Bool
    var prompts = ProjectPrompts()
    private var lifetime = UUID()
    private var busy = false
    private var openRequirements: Bool
    private var installation: InstallationScope?
    var editor: ProjectEditor?
    var saved: Data?
    var waiting: String?
    var conflict = false
    var target: DraftScope { .init(projectID: id, form: "project-settings:v1") }

    package init(client: ChecklistClient, projectID: String, authorized: @escaping @MainActor () -> Bool,
                 refresh: @escaping @MainActor () -> Void, openRequirements: Bool = false) {
        self.openRequirements = openRequirements
        self.client = client
        id = projectID
        permitted = authorized
        self.refresh = refresh
    }

    package func end() {
        lifetime = UUID()
        prompts.cancel()
        editor = nil
        waiting = nil
        saved = nil
        conflict = false
    }

    private func live(_ expected: UUID) -> Bool { expected == lifetime && authorized }

    private func session(_ body: @MainActor (ProjectSettingsClient) async throws -> AdminSnapshot) async throws -> AdminSnapshot {
        guard !busy else { throw ClientError.stale }
        guard authorized else { end(); throw ClientError.revoked }
        busy = true
        defer { busy = false }
        let stamp = lifetime
        let scope: InstallationScope
        do { scope = try await client.currentScope() }
        catch { end(); throw error }
        guard live(stamp), installation == nil || scope == installation else { end(); throw ClientError.stale }
        installation = scope
        let channel = ProjectSettingsClient(client: client, scope: scope) { [weak self] in
            await self?.live(stamp) == true
        }
        do {
            let result = try await body(channel)
            try await channel.authorize()
            guard live(stamp) else { throw ClientError.revoked }
            return result
        } catch {
            if !live(stamp) || WatchIssue(error) == .denied || Task.isCancelled { end() }
            throw error
        }
    }

    package func read() async throws -> AdminSnapshot {
        try await session { channel in
            try await self.reload(channel)
            return try self.snapshot()
        }
    }

    func reload(_ channel: ProjectSettingsClient) async throws {
        let previous = waiting == nil && !conflict ? editor : nil
        editor = nil
        let record = try await channel.projectSettings(id)
        let taxonomy = try await channel.read("taxonomy", project: id)
        if let project = taxonomy["project_id"].string, project.opaqueID != id.opaqueID { throw ClientError.stale }
        try await channel.verify(ProjectRevision(record, project: id))
        var current = try ProjectEditor(project: record, id: id, taxonomy: taxonomy)
        let data = try await client.draftSnapshot(target, in: channel.scope).data
        let pending = try await client.featureCommand(for: target)
        try await channel.authorize()
        conflict = false
        if let data {
            do { try JSONDecoder().decode(SettingsDraft.self, from: data).restore(into: &current) }
            catch { conflict = true }
        }
        if pending == nil { restoreNavigation(&current, from: previous, hasDraft: data != nil) }
        openRequirements = false
        saved = data
        waiting = pending?.id
        editor = current
    }

    private func restoreNavigation(_ current: inout ProjectEditor, from previous: ProjectEditor?, hasDraft: Bool) {
        guard !current.archived else { return }
        if let previous, !conflict, !previous.archived { current.resumeNavigation(from: previous) }
        if openRequirements, !hasDraft { current.section = .workflow }
    }

    func snapshot(_ status: AdminStatus = .ready, _ message: String = "") throws -> AdminSnapshot {
        guard authorized, let editor else { throw ClientError.revoked }
        if waiting != nil {
            return try limited("Waiting for a result", action: .init("check_result", "Check result"), status: .pending)
        }
        if conflict {
            return try limited("An earlier draft no longer matches the project.",
                               action: .init("discard_draft", "Discard old draft…", "danger"), status: .stale)
        }
        return try editor.display.snapshot(status, message)
    }

    private func limited(_ text: String, action: SettingsControl, status: AdminStatus) throws -> AdminSnapshot {
        try SettingsDisplay(title: editor?.title ?? "Project settings", section: "", sections: [],
                            groups: [.init(text, actions: [action])]).snapshot(status)
    }

    package func draft(_ name: String, values: [String: String]) async throws -> AdminSnapshot {
        try await session { channel in
            guard var edited = self.editor, self.waiting == nil, !self.conflict else { throw ClientError.stale }
            do {
                try edited.edit(name, values: values)
                try await self.keep(edited, channel: channel)
                return try self.snapshot(.saved)
            } catch ClientError.invalidRequest {
                return try self.snapshot(.refused, "Check the entered values and try again.")
            } catch ClientError.journalFull {
                return try self.snapshot(.refused, "This Mac has no more room for drafts. Finish another draft and try again.")
            } catch ClientError.stale {
                try await self.reload(channel)
                return try self.snapshot(.stale)
            }
        }
    }

    func keep(_ edited: ProjectEditor, channel: ProjectSettingsClient) async throws {
        let data = try SettingsDraft(edited).content()
        let previous = saved
        try await channel.verify(edited.basis)
        guard try await client.featureCommand(for: target) == nil else { throw ClientError.stale }
        try await channel.authorize()
        try await client.updateDraft(target) { current in
            guard current == previous else { throw ClientError.stale }
            return data
        }
        try await channel.authorize()
        saved = data
        editor = edited
    }

    package func propose(_ name: String) async throws -> AdminSnapshot {
        try await session { channel in
            do { return try await self.perform(name, channel: channel) }
            catch ClientError.invalidRequest { return try self.snapshot(.refused, "Check your changes before continuing.") }
            catch ClientError.stale {
                try await self.reload(channel)
                return try self.snapshot(.stale)
            } catch ClientError.refused(let status, _) where status == 409 || status == 412 {
                try await self.reload(channel)
                return try self.snapshot(.refused, "The project changed or refused the update. Review the settings.")
            }
        }
    }

    private func perform(_ name: String, channel: ProjectSettingsClient) async throws -> AdminSnapshot {
        guard var current = editor else { throw ClientError.stale }
        if let waiting {
            guard name == "check_result" else { throw ClientError.invalidRequest }
            return try await reconcile(waiting, channel: channel)
        }
        if conflict { return try await discard(name, channel: channel) }
        guard let control = current.display.controls.first(where: { $0.name == name }) else { throw ClientError.invalidRequest }
        if let warning = current.unfinishedEdit(before: name) { return try snapshot(.refused, warning) }
        if try current.navigate(name) {
            let edits = ["add_pin", "remove_pin", "customize_checks", "reset_checks", "add_check"]
            if (name == "cancel_edit" && saved != nil) || edits.contains(name) || name.hasPrefix("remove_check_") {
                try await keep(current, channel: channel)
            } else { editor = current }
            return try snapshot()
        }
        try await verify(current, channel: channel)
        return try await execute(control, editor: current, channel: channel)
    }

    func verify(_ current: ProjectEditor, channel: ProjectSettingsClient) async throws {
        let latest = try await channel.projectSettings(id)
        guard latest["id"].string.opaqueID == id.opaqueID, latest["revision"].integer == current.basis.revision,
              latest["policy"] == current.project["policy"], latest["archived"] == current.project["archived"],
              latest["workspace_binding"] == current.project["workspace_binding"] else { throw ClientError.stale }
        guard try await client.featureCommand(for: target) == nil,
              try await client.draftSnapshot(target, in: channel.scope).data == saved else { throw ClientError.stale }
        try await channel.authorize()
    }

    private func discard(_ name: String, channel: ProjectSettingsClient) async throws -> AdminSnapshot {
        guard name == "discard_draft" else { throw ClientError.invalidRequest }
        guard prompts.confirm("Discard draft", project: editor?.title ?? "Project settings",
                              summary: "Discard the draft from the previous revision?") else { return try snapshot(.cancelled) }
        try await channel.authorize()
        let previous = saved
        try await client.updateDraft(target) { current in
            guard previous == current else { throw ClientError.stale }
            return nil
        }
        try await reload(channel)
        return try snapshot()
    }
}
