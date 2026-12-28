import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct ProjectSettingsSheet: View {
    private let client: ChecklistClient?
    private let project: WatchValue
    private let openRequirements: Bool
    @Environment(\.dismiss) private var dismiss
    @Environment(\.projectSettingsNavigation) private var navigate
    @State private var tab = ProjectSettingsTab.settings

    public init(project: WatchValue, client: ChecklistClient?, openRequirements: Bool = false) {
        self.client = client
        self.project = project
        self.openRequirements = openRequirements
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            HStack(spacing: Spacing.control) {
                ProjectIconView(project: project, size: 28)
                heading(project.text("name") ?? "Project settings")
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            Picker("Project settings", selection: $tab) {
                ForEach(ProjectSettingsTab.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            Divider()
            if let id = project["id"].string, !id.isEmpty {
                pane(id)
                navigation(id)
            } else {
                ContentUnavailableView("Project unavailable", systemImage: "folder.badge.questionmark")
            }
        }
        .padding(Spacing.page)
        .frame(minWidth: 650, idealWidth: 720, minHeight: 560, idealHeight: 640)
        .tint(.checklistAccent)
    }

    @ViewBuilder private func navigation(_ id: String) -> some View {
        if let navigate {
            HStack {
                Button("Tickets") { navigate(.tickets, id) }
                Button("Epics") { navigate(.epics, id) }
            }
        }
    }

    @ViewBuilder private func pane(_ id: String) -> some View {
        switch tab {
        case .settings:
            AdministrationView(openRequirements ? .requirements : .settings, client: client, project: id)
        case .storage:
            AdministrationView(.storage, client: client, project: id)
        case .media:
            AdministrationView(.reviewTypes, client: client, project: id)
        case .integrations:
            ProjectIntegrationPane(project: project, client: client)
        }
    }
}

public enum ProjectSettingsTab: String, CaseIterable {
    case settings = "Project"
    case storage = "Storage"
    case media = "Media review"
    case integrations = "Integrations"
}

public enum ProjectSettingsDestination: Sendable {
    case tickets, epics
}

public typealias ProjectSettingsNavigation = @MainActor (ProjectSettingsDestination, String) -> Void

public extension EnvironmentValues {
    @Entry var projectSettingsNavigation: ProjectSettingsNavigation? = nil
}
