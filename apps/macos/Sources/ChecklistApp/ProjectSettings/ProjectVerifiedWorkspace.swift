import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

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

    var body: some View {
        Group {
            if reading {
                ProgressView().controlSize(.small)
            } else if let issue {
                Text(issue).foregroundStyle(Color.checklistSecondaryText)
            } else {
                LabeledContent("Verified workspace", value: label ?? "No verified binding")
            }
        }
        .task(id: access.client.map(ObjectIdentifier.init)) { await read() }
    }

    private func read() async {
        reading = true
        label = nil
        issue = nil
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
