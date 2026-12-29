import ChecklistOwner
import ChecklistProjectSettings
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

extension ProjectAdminDesk {
    private func feature(_ name: String) throws -> CommandFeature {
        try journal.feature(SettingsAction(name: name, draftDigest: saved?.ownerDigest))
    }

    func execute(_ control: SettingsControl, editor: ProjectEditor, channel: ProjectSettingsClient) async throws -> AdminSnapshot {
        switch control.name {
        case "choose_folder", "copy_binding": return try await workspace(control, editor: editor, channel: channel)
        case "choose_image": return try await icon(editor, channel: channel)
        case "preview_retirement":
            guard let status = editor.taxa.selection, status.kind == .status else { throw ClientError.invalidRequest }
            let preview = try await StatusRetirement.load(status, over: channel)
            try await verify(editor, channel: channel)
            self.editor?.taxa.retirement = preview
            return try snapshot()
        default: return try await save(control, editor: editor, channel: channel)
        }
    }

    private func workspace(_ control: SettingsControl, editor: ProjectEditor,
                           channel: ProjectSettingsClient) async throws -> AdminSnapshot {
        if control.name == "choose_folder" {
            guard let folder = prompts.choose(folder: true) else { return try snapshot(.cancelled) }
            try await verify(editor, channel: channel)
            self.editor?.selectedFolder = folder.lastPathComponent
            return try snapshot()
        }
        let text = try ProjectSetupGuidance.workspaceBindInstruction(projectID: id, origin: client.origin)
        guard prompts.confirm(control.label, project: editor.title, summary: text) else { return try snapshot(.cancelled) }
        try await verify(editor, channel: channel)
        guard ProjectSetupGuidance.copy(text) else { return try snapshot(.refused, "Couldn’t copy instructions.") }
        return try snapshot(.recorded, "Instructions copied. An enrolled host must verify the folder.")
    }

    private func icon(_ editor: ProjectEditor, channel: ProjectSettingsClient) async throws -> AdminSnapshot {
        guard let url = prompts.choose(folder: false) else { return try snapshot(.cancelled) }
        try await verify(editor, channel: channel)
        guard let file = try? ProjectIconFile(url) else {
            return try snapshot(.refused, "Choose a still PNG, JPEG or WebP under 5 MiB and up to 2,048 pixels per edge.")
        }
        guard prompts.confirm("Use image", project: editor.title, summary: "Use “\(file.name)” as the project icon?")
        else { return try snapshot(.cancelled) }
        try await verify(editor, channel: channel)
        let upload = ProjectIconUpload(file: file, basis: editor.basis)
        var active = channel
        active.feature = try feature("choose_image")
        let result = try await upload.start(over: active)
        try await active.authorize()
        switch result {
        case .pending(let id, _): waiting = id
        case .finished:
            guard let command = try await journal.pending() else { throw ClientError.stale }
            return try await finish(command.id, channel: channel)
        }
        return try snapshot()
    }

    private func save(_ control: SettingsControl, editor: ProjectEditor,
                      channel: ProjectSettingsClient) async throws -> AdminSnapshot {
        let command = try editor.command(control.name, over: channel)
        let detail = editor.confirmText(for: control.name)
        let project = editor.title + " · Revision \(editor.basis.revision)"
        guard prompts.confirm(control.label, project: project, summary: detail) else { return try snapshot(.cancelled) }
        try await verify(editor, channel: channel)
        var active = channel
        active.feature = try feature(control.name)
        let result = try await active.send(command)
        try await active.authorize()
        switch result {
        case .pending(let id):
            waiting = id
            return try snapshot()
        case .committed(let id, let data):
            if control.name == "preview_workflow" { return try await preview(id, data: data, channel: channel) }
            return try await finish(id, channel: channel)
        }
    }

    private func preview(_ id: String, data: WatchValue, channel: ProjectSettingsClient) async throws -> AdminSnapshot {
        guard let editor else { throw ClientError.stale }
        try await journal.retire(id)
        try await verify(editor, channel: channel)
        let preview = try ProjectPolicyPreview(data, draft: editor.policy.change, basis: editor.basis)
        self.editor?.policy.preview = preview
        waiting = nil
        return try snapshot(.recorded, "Preview ready. Check the affected tickets before applying.")
    }

    func reconcile(_ id: String, channel: ProjectSettingsClient) async throws -> AdminSnapshot {
        let entry = try await journal.pendingDetails(id: id)
        try await channel.authorize()
        let recovered = try await journal.recover(id, retiringAbsence: true, swallowingTransient: true)
        try await channel.authorize()
        switch recovered {
        case .absent:
            try await reload(channel)
            return try snapshot(.stale, "The server has no record of this change. Review the settings before trying again.")
        case .pending:
            return try snapshot()
        case .committed(_, let data):
            if entry.command.state.name == "preview_workflow" {
                return try await recoveredPreview(id, data: data, arguments: entry.command.arguments,
                                                  action: entry.command.state, channel: channel)
            }
            if entry.method == "upload_reserve" || entry.method == "upload_commit" {
                try await journal.retire(id)
                try await reload(channel)
                return try snapshot(.cancelled, "The image transfer stopped before import. Choose the image again.")
            }
            return try await finish(id, channel: channel)
        }
    }

    private func recoveredPreview(_ id: String, data: WatchValue, arguments: Data, action: SettingsAction,
                                  channel: ProjectSettingsClient) async throws -> AdminSnapshot {
        let args = try JSONDecoder().decode(WatchValue.self, from: arguments)
        guard !conflict, action.draftDigest == saved?.ownerDigest, let editor,
              args["policy"] == editor.policy.change.policy, args["mode"].string == editor.policy.change.mode else {
            try await journal.retire(id)
            throw ClientError.stale
        }
        return try await preview(id, data: data, channel: channel)
    }

    private func finish(_ id: String, channel: ProjectSettingsClient) async throws -> AdminSnapshot {
        try await channel.authorize()
        let action = try await journal.pendingDetails(id: id).command.state
        if let previous = saved, action.draftDigest == previous.ownerDigest {
            var draft = try JSONDecoder().decode(SettingsDraft.self, from: previous)
            let latest = try await channel.projectSettings(self.id)
            let remainder = try draft.remaining(after: action.name, project: latest)
            try await channel.authorize()
            _ = try await journal.replaceDraft(remainder, in: channel.scope, where: { $0 == previous })
        }
        try await channel.authorize()
        try await journal.retire(id)
        try await channel.authorize()
        refresh()
        try await reload(channel)
        return try snapshot(.recorded, "Project updated.")
    }
}
