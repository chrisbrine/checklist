import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct NewProjectSheet: View {
    private let client: ChecklistClient?
    private let created: (String) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var identity = ProjectIdentity()
    @State private var operation = ProjectOperation()
    @State private var copied = false
    @State private var copyIssue: String?

    public init(client: ChecklistClient?, created: @escaping (String) -> Void) {
        self.client = client
        self.created = created
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            heading("New project")
            ProjectIdentityFields(identity: $identity).disabled(operation.blocked)
            section("Workspace") { ProjectWorkspaceBinding(project: .null) }
            if let copyIssue { Text(copyIssue).foregroundStyle(Color.checklistSecondaryText) }
            ProjectOperationFeedback(operation: operation, check: check)
            HStack {
                Button("Cancel") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                    .disabled(!operation.canDismiss)
                Button(copied ? "Copied MCP instruction" : "Copy MCP instruction", action: copySetupInstruction)
                    .disabled(client == nil || operation.blocked || !identity.valid)
                Spacer()
                Button("Create project", action: create)
                    .buttonStyle(.borderedProminent)
                    .keyboardShortcut(.defaultAction)
                    .disabled(client == nil || operation.blocked || !identity.valid)
            }
        }
        .padding(Spacing.page)
        .frame(width: 500)
        .onChange(of: identity) { _, _ in copied = false; copyIssue = nil }
        .onDisappear { operation.close() }
        .onChange(of: client.map(ObjectIdentifier.init)) { _, _ in operation.detach() }
        .interactiveDismissDisabled(!operation.canDismiss)
    }

    private func copySetupInstruction() {
        guard let client, let text = try? ProjectSetupGuidance.createInstruction(identity: identity, origin: client.origin) else {
            return
        }
        copied = ProjectSetupGuidance.copy(text)
        copyIssue = copied ? nil : "The instruction could not be copied."
    }

    private func create() {
        guard let client, identity.valid else { return }
        let command = ProjectCommand(method: "project_create", project: nil, subject: "new-project", fields: identity.fields)
        operation.run(client, start: { channel in try await ProjectStep.send(command, through: channel) }, finished: finish)
    }

    private func check() {
        if let client { operation.recover(client) }
    }

    private func finish(_ data: WatchValue) {
        guard let id = data["id"].string ?? data["project"]["id"].string, !id.isEmpty else { return }
        created(id)
        dismiss()
    }
}

public struct ArchivedProjectBanner: View {
    private let project: WatchValue
    private let client: ChecklistClient?
    private let refresh: () -> Void
    @State private var operation = ProjectOperation()

    public init(project: WatchValue, client: ChecklistClient?, refresh: @escaping () -> Void) {
        self.project = project
        self.client = client
        self.refresh = refresh
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text("This project is archived. Restore it to make changes.")
            ProjectArchiveButton(project: project, client: client, operation: operation, finished: refresh)
            ProjectOperationFeedback(operation: operation, check: check)
        }
        .checklistCard(padding: Spacing.control)
        .onDisappear { operation.close() }
        .onChange(of: client.map(ObjectIdentifier.init)) { _, _ in operation.detach() }
    }

    private func check() {
        if let client { operation.recover(client) }
    }
}

struct ProjectArchiveButton: View {
    let project: WatchValue
    let client: ChecklistClient?
    let operation: ProjectOperation
    let finished: () -> Void
    @State private var confirmed: ProjectRevision?

    private var archived: Bool { project["archived"].bool == true }
    private var action: String { archived ? "Restore project" : "Archive project" }

    var body: some View {
        Button(action + "…") {
            if let id = project["id"].string { confirmed = try? ProjectRevision(project, project: id) }
        }
        .disabled(client == nil || operation.blocked || project["revision"].integer == nil)
        .confirmationDialog(action + "?", isPresented: Binding(
            get: { confirmed != nil }, set: { if !$0 { confirmed = nil } }
        )) {
            Button(action, role: archived ? nil : .destructive, action: apply)
        } message: {
            Text(archived ? "This project will return to the active list." :
                "Archived projects remain available to browse. Projects with active work or open owner requests cannot be archived.")
        }
        .onChange(of: project) { _, _ in confirmed = nil }
    }

    private func apply() {
        guard let client, let confirmed else { return }
        let command = ProjectCommand.archive(confirmed, archived: !archived)
        operation.run(client, start: { channel in try await ProjectStep.send(command, through: channel) }) { _ in
            finished()
        }
    }
}

struct ProjectWorkspaceBinding: View {
    let project: WatchValue
    @State private var choose = false
    @State private var selectedName: String?

    var body: some View {
        LabeledContent("Verified workspace", value: project.text("workspace_label") ?? "No verified binding shown")
        Button("Choose folder…") { choose = true }
            .fileImporter(isPresented: $choose, allowedContentTypes: [.folder]) { result in
                selectedName = try? result.get().lastPathComponent
            }
        if let selectedName { LabeledContent("Selected folder", value: selectedName) }
        Text(ProjectSetupGuidance.creationNote)
            .foregroundStyle(Color.checklistSecondaryText)
    }
}
