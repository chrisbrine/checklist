import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct ProjectPickerButton: View {
    private let projects: [WatchValue]
    private let currentID: String?
    private let select: (String?) -> Void
    private let create: () -> Void
    private let settings: () -> Void
    @State private var presented = false

    public init(projects: [WatchValue], currentID: String?, select: @escaping (String?) -> Void,
                create: @escaping () -> Void, settings: @escaping () -> Void) {
        self.projects = projects
        self.currentID = currentID
        self.select = select
        self.create = create
        self.settings = settings
    }

    public var body: some View {
        Button { presented.toggle() } label: {
            HStack(spacing: Spacing.small) {
                if let current { ProjectIconView(project: current, size: 18) }
                else { Image(systemName: "folder").accessibilityHidden(true) }
                Text(current?.text("name") ?? "All projects")
                Image(systemName: "chevron.down").checklistFont(.micro).accessibilityHidden(true)
            }
        }
        .help("Switch project")
        .popover(isPresented: $presented, arrowEdge: .bottom) {
            ProjectPickerChoices(projects: projects, currentID: currentID, select: selectProject,
                                 create: createProject, settings: openSettings)
        }
    }

    private var current: WatchValue? {
        guard let currentID else { return nil }
        return projects.first { $0["id"].string.opaqueID == currentID.opaqueID }
    }

    private func selectProject(_ id: String?) {
        presented = false
        select(id)
    }

    private func createProject() {
        presented = false
        create()
    }

    private func openSettings() {
        presented = false
        settings()
    }
}

struct ProjectPickerChoices: View {
    let projects: [WatchValue]
    let currentID: String?
    let select: (String?) -> Void
    let create: () -> Void
    let settings: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Button("All projects") { select(nil) }
            ScrollView {
                LazyVStack(alignment: .leading, spacing: Spacing.small) {
                    ForEach(activeProjects, content: choice)
                }
            }.frame(maxHeight: 280)
            Divider()
            Button("New Project…", action: create)
            if currentID != nil { Button("Project Settings…", action: settings) }
        }
        .padding(Spacing.control)
        .frame(width: 260)
    }

    private var activeProjects: [PickerProject] {
        projects.filter { $0["archived"].bool != true }.compactMap(PickerProject.init)
    }

    private func choice(_ project: PickerProject) -> some View {
        Button { select(project.projectID) } label: {
            HStack(spacing: Spacing.small) {
                ProjectIconView(project: project.record, size: 18)
                Text(project.record.text("name") ?? project.projectID)
                Spacer()
                if currentID.opaqueID == project.id {
                    Image(systemName: "checkmark").accessibilityLabel("Selected project")
                }
            }
        }
        .buttonStyle(.plain)
    }
}

private struct PickerProject: Identifiable {
    let projectID: String
    let record: WatchValue
    var id: OpaqueID { projectID.opaqueID }

    init?(_ record: WatchValue) {
        guard let id = record["id"].string, !id.isEmpty else { return nil }
        projectID = id
        self.record = record
    }
}
