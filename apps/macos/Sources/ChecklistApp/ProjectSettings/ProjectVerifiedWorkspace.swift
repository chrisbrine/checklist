import AppKit
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package enum ProjectSetupGuidance {
    static let creationNote =
        "Creating a project creates only the project record. It binds no folder, attaches no conversation, and claims no work. After creation, verify a Mac machine workspace or bind an enrolled container folder with `project_workspace_bind`."

    static func createInstruction(identity: ProjectIdentity, origin: ServerOrigin) throws -> String {
        guard identity.valid else { throw ClientError.invalidRequest }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let arguments = try encoder.encode(identity.fields)
        return """
            Use the Checklist installation at \(origin.description).
            Check `project_resolve` and `project_list` first so you do not duplicate an existing project.
            Omit `command_id` on a fresh MCP write so the broker obtains a server-issued ID, then call the Checklist MCP tool `project_create` with these arguments (no `project_id` and no `root_path`):
            \(String(decoding: arguments, as: UTF8.self))
            If a reply is lost, check `command_status` using your current enrolled `project_id` and reuse the original `command_id` only with these identical arguments. Never repeat `project_create` as a fresh write.
            Creating a project binds no folder, attaches no conversation (`session_attach_task`), and claims no work (`work_claim`). If `caller_access` is true and your container sits at a top-level `/workspaces/<folder>` root that should resolve this project, call `project_workspace_bind` separately with the returned `project_id`.
            """
    }

    package static func workspaceBindInstruction(projectID: String, origin: ServerOrigin) throws -> String {
        guard projectID.utf8.count == 36, let parsed = UUID(uuidString: projectID),
              parsed.uuidString.lowercased() == projectID.lowercased() else {
            throw ClientError.invalidRequest
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let arguments = try encoder.encode(["project_id": projectID])
        return """
            Use the Checklist installation at \(origin.description).
            Creating a project does not bind a folder, attach a conversation, or claim work.
            From the top-level `/workspaces/<folder>` root of an enrolled container conversation with live access to this exact project, call the Checklist MCP tool `project_workspace_bind` with these arguments (omit `command_id`):
            \(String(decoding: arguments, as: UTF8.self))
            If a reply is lost, check `project_resolve` before repeating the same `project_workspace_bind` call; never repeat `project_create`. Folder binding leaves conversation attachment (`session_attach_task`) and ticket claims (`work_claim`) unchanged.
            """
    }

    @MainActor
    package static func copy(_ text: String) -> Bool {
        NSPasteboard.general.clearContents()
        return NSPasteboard.general.setString(text, forType: .string)
    }
}

extension ProjectSettingsClient {
    func verifiedWorkspaceLabel(project: String) async throws -> String? {
        let settings: WatchValue
        do {
            settings = try await read("settings", project: project)
        } catch let error as ClientError where error.isUnavailableProjection {
            try await authorize()
            return nil
        }
        guard settings["id"].string.opaqueID == project.opaqueID else { throw ClientError.stale }
        let binding = settings["workspace_binding"]
        if binding == .null { return nil }
        _ = try binding.requiredRevision()
        return try binding.requiredText("label")
    }
}

struct ProjectVerifiedWorkspace: View {
    let access: ProjectPanelAccess
    @State private var label: String?
    @State private var issue: String?
    @State private var reading = true
    @State private var copied = false
    @State private var copyIssue: String?

    var body: some View {
        Group {
            if reading {
                ProgressView().controlSize(.small)
            } else if let issue {
                Text(issue).foregroundStyle(Color.checklistSecondaryText)
            } else {
                workspaceContent
            }
        }
        .task(id: access.client.map(ObjectIdentifier.init)) { await read() }
    }

    @ViewBuilder
    private var workspaceContent: some View {
        LabeledContent("Verified workspace", value: label ?? "No verified binding")
        if label == nil, let instruction = bindInstruction {
            Button(copied ? "Copied folder binding instruction" : "Copy folder binding instruction") {
                copy(instruction)
            }
            if let copyIssue { Text(copyIssue).foregroundStyle(Color.checklistSecondaryText) }
        }
    }

    private var bindInstruction: String? {
        guard access.writable, let client = access.client, let projectID = access.project["id"].string else { return nil }
        return try? ProjectSetupGuidance.workspaceBindInstruction(projectID: projectID, origin: client.origin)
    }

    private func copy(_ instruction: String) {
        copied = ProjectSetupGuidance.copy(instruction)
        copyIssue = copied ? nil : "The instruction could not be copied."
    }

    private func read() async {
        reading = true
        label = nil
        issue = nil
        copied = false
        copyIssue = nil
        defer { if !Task.isCancelled { reading = false } }
        guard let client = access.client, let project = access.project["id"].string else { return }
        do {
            let channel = try await access.operation.channel(for: client)
            let current = try await channel.verifiedWorkspaceLabel(project: project)
            try Task.checkCancellation()
            label = current
        } catch {
            if !Task.isCancelled { issue = WatchIssue(error).title }
        }
    }
}
