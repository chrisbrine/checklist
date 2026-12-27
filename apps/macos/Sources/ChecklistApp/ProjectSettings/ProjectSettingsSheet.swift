import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI
import UniformTypeIdentifiers

public struct OwnerProjectSettingsButton<Storage: View>: View {
    private let project: WatchValue
    private let client: ChecklistClient?
    private let refresh: () -> Void
    private let storage: () -> Storage
    @State private var presented = false

    public init(project: WatchValue, client: ChecklistClient?, refresh: @escaping () -> Void,
                @ViewBuilder storage: @escaping () -> Storage) {
        self.project = project
        self.client = client
        self.refresh = refresh
        self.storage = storage
    }

    public var body: some View {
        Button("Project settings…") { presented = true }
            .sheet(isPresented: $presented) {
                ProjectSettingsSheet(project: project, client: client, refresh: refresh, storage: storage)
                    .id(project["id"].string.opaqueID)
            }
    }
}

public struct ProjectSettingsSheet<Storage: View>: View {
    private let client: ChecklistClient?
    private let refresh: () -> Void
    private let storage: () -> Storage
    @Environment(\.dismiss) private var dismiss
    @Environment(\.projectSettingsNavigation) private var navigate
    @Environment(\.projectMediaSettings) private var mediaSettings
    @State private var project: WatchValue
    @State private var tab: ProjectSettingsTab
    @State private var operation = ProjectOperation()
    @State private var projectChanged = UUID()
    @State private var readIssue: String?

    public init(project: WatchValue, client: ChecklistClient?, refresh: @escaping () -> Void,
                initialTab: ProjectSettingsTab = .identity, @ViewBuilder storage: @escaping () -> Storage) {
        self.client = client
        self.refresh = refresh
        self.storage = storage
        _project = State(initialValue: project)
        _tab = State(initialValue: initialTab)
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            HStack(spacing: Spacing.control) {
                ProjectIconView(project: project, size: 28)
                heading(project.text("name") ?? "Project settings")
                Spacer()
                Button("Done") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                    .disabled(!operation.canDismiss)
            }
            Picker("Project settings", selection: $tab) {
                ForEach(availableTabs, id: \.self) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .disabled(operation.blocked)
            Divider()
            pane.id(projectChanged)
            projectNavigation
            ProjectOperationFeedback(operation: operation, check: check)
            if let readIssue { Text(readIssue).foregroundStyle(Color.checklistSecondaryText) }
        }
        .padding(Spacing.page)
        .frame(minWidth: 650, idealWidth: 720, minHeight: 500, idealHeight: 640)
        .tint(.checklistAccent)
        .onDisappear { operation.close() }
        .onChange(of: client.map(ObjectIdentifier.init)) { _, _ in operation.detach() }
        .interactiveDismissDisabled(!operation.canDismiss)
    }

    @ViewBuilder
    private var pane: some View {
        let id = project["id"].string
        if tab == .storage {
            Form { storage() }.formStyle(.grouped)
                .administration(.storage, client: client, project: id)
        } else if tab == .media, let mediaSettings {
            mediaSettings.render(project)
                .administration(.reviewTypes, client: client, project: id)
        } else {
            scrollingPane
                .administration(.settings, client: client, project: id, changed: reloadSettings)
                .disabled(operation.blocked)
        }
    }

    private func reloadSettings() {
        guard let client, let id = project["id"].string else { return }
        Task { await reload(client, id: id) }
    }

    private var availableTabs: [ProjectSettingsTab] {
        ProjectSettingsTab.allCases.filter { $0 != .media || mediaSettings != nil }
    }

    private var scrollingPane: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Spacing.section) {
                switch tab {
                case .identity:
                    ProjectPresentationPanel(access: access)
                case .work:
                    ProjectWorkPanel(access: access)
                case .taxonomy:
                    ProjectTaxonomyPanel(access: access)
                case .storage, .media:
                    EmptyView()
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.vertical, Spacing.small)
        }
        .defaultScrollAnchor(.top)
    }

    @ViewBuilder
    private var projectNavigation: some View {
        if let navigate, let id = project["id"].string {
            HStack {
                Button("Tickets") { open(.tickets, project: id, using: navigate) }
                Button("Epics") { open(.epics, project: id, using: navigate) }
            }
            .disabled(!operation.canDismiss)
        }
    }

    private func open(_ destination: ProjectSettingsDestination, project: String, using navigate: ProjectSettingsNavigation) {
        dismiss()
        navigate(destination, project)
    }

    private var access: ProjectPanelAccess {
        ProjectPanelAccess(project: project, client: client, operation: operation, complete: complete)
    }

    private func check() {
        if let client { operation.recover(client) }
    }

    private func complete(_ result: WatchValue) {
        refresh()
        guard let id = project["id"].string, let client else { return }
        if result["id"].string.opaqueID == id.opaqueID, let new = result["revision"].integer,
           new > (project["revision"].integer ?? 0), result["name"].string != nil {
            project = result
            projectChanged = UUID()
        } else {
            Task { await reload(client, id: id) }
        }
    }

    private func reload(_ client: ChecklistClient, id: String) async {
        do {
            let channel = try await operation.channel(for: client)
            project = try await channel.project(id)
            projectChanged = UUID()
            readIssue = nil
        } catch {
            readIssue = WatchIssue(error).title
        }
    }
}

public enum ProjectSettingsDestination: Sendable {
    case tickets, epics
}

public typealias ProjectSettingsNavigation = @MainActor (ProjectSettingsDestination, String) -> Void

public extension EnvironmentValues {
    @Entry var projectSettingsNavigation: ProjectSettingsNavigation? = nil
}

package extension EnvironmentValues {
    @Entry var projectMediaSettings: ProjectMediaSettingsContent? = nil
}

package struct ProjectMediaSettingsContent: Equatable {
    private let client: ChecklistClient
    private let viewID: UUID
    let render: @MainActor (WatchValue) -> AnyView

    package init(client: ChecklistClient, viewID: UUID, render: @MainActor @escaping (WatchValue) -> AnyView) {
        self.client = client
        self.viewID = viewID
        self.render = render
    }

    package static func == (lhs: Self, rhs: Self) -> Bool { lhs.client === rhs.client && lhs.viewID == rhs.viewID }
}

public enum ProjectSettingsTab: String, CaseIterable {
    case identity = "Identity"
    case work = "Work"
    case taxonomy = "Statuses & tags"
    case storage = "Storage"
    case media = "Media review"
}

@MainActor
struct ProjectPanelAccess {
    let project: WatchValue
    let client: ChecklistClient?
    let operation: ProjectOperation
    let complete: (WatchValue) -> Void

    var writable: Bool { client != nil && !operation.blocked && project["archived"].bool != true }
    var reference: ProjectRevision? {
        guard let id = project["id"].string else { return nil }
        return try? ProjectRevision(project, project: id)
    }

    func submit(_ command: ProjectCommand) {
        guard let client else { return }
        operation.run(client, start: { channel in try await ProjectStep.send(command, through: channel) }, finished: complete)
    }
}

private struct ProjectPresentationPanel: View {
    let access: ProjectPanelAccess
    @State private var identity: ProjectIdentity
    @State private var chooseImage = false
    @State private var clearImage = false
    @State private var fileIssue: String?

    init(access: ProjectPanelAccess) {
        self.access = access
        _identity = State(initialValue: ProjectIdentity(access.project))
    }

    var body: some View {
        section("Project identity") {
            ProjectIdentityFields(identity: $identity)
            Button("Save identity", action: save)
                .buttonStyle(.borderedProminent)
                .disabled(!identity.valid || identity.edits(from: .init(access.project)).isEmpty)
        }
        .disabled(!access.writable)
        section("Project icon") {
            iconControls
            if let fileIssue { Text(fileIssue).foregroundStyle(Color.checklistSecondaryText) }
        }
        .disabled(!access.writable)
        .fileImporter(isPresented: $chooseImage, allowedContentTypes: [.png, .jpeg, .webP], onCompletion: chosenImage)
        .confirmationDialog("Clear the imported icon?", isPresented: $clearImage) {
            Button("Clear image", role: .destructive, action: clear)
        } message: {
            Text("The selected symbol and accent will be used.")
        }
        section("Workspace") { ProjectVerifiedWorkspace(access: access) }
        section("Archive") {
            ProjectArchiveButton(project: access.project, client: access.client, operation: access.operation) {
                access.complete(.null)
            }
        }
    }

    private var iconControls: some View {
        HStack {
            ProjectIconView(project: access.project, size: 36)
            Button("Choose image…") { chooseImage = true }
            if access.project["icon_asset"]["object_id"].string != nil {
                Button("Clear image…") { clearImage = true }
            }
        }
    }

    private func chosenImage(_ result: Result<URL, any Error>) {
        do { importImage(try result.get()) }
        catch { fileIssue = WatchIssue(error).title }
    }

    private func save() {
        guard access.writable, identity.valid, let basis = access.reference else { return }
        let changes = identity.edits(from: .init(access.project))
        guard !changes.isEmpty else { return }
        access.submit(.edit(basis, changes))
    }

    private func clear() {
        guard access.writable, let basis = access.reference else { return }
        access.submit(.bound("project_icon_clear", basis))
    }

    private func importImage(_ url: URL) {
        guard access.writable, let client = access.client, let basis = access.reference else { return }
        fileIssue = nil
        access.operation.run(client, start: { channel in
            let upload = try ProjectIconUpload(file: ProjectIconFile(url), basis: basis)
            return try await upload.start(over: channel)
        }, finished: access.complete)
    }
}
