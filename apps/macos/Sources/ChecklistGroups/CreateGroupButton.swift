import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct CreateGroupButton: View {
    let kind: ChecklistGroupKind
    let projects: [WatchRow]
    let initialProject: WatchID?
    let client: ChecklistClient?
    let onCreated: (WatchID) -> Void

    @State private var isPresented = false

    package init(
        kind: ChecklistGroupKind, projects: [WatchRow], initialProject: WatchID?,
        client: ChecklistClient?, onCreated: @escaping (WatchID) -> Void
    ) {
        self.kind = kind
        self.projects = projects
        self.initialProject = initialProject
        self.client = client
        self.onCreated = onCreated
    }

    package var body: some View {
        Button("New \(kind.title)", systemImage: "plus") { isPresented = true }
            .disabled(client == nil || activeProjects.isEmpty)
            .sheet(isPresented: $isPresented, content: creationSheet)
    }

    private var activeProjects: [WatchRow] { projects.filter { $0.value["archived"].bool != true } }

    @ViewBuilder private func creationSheet() -> some View {
        if let client {
            GroupCreationSheet(kind: kind, projects: activeProjects, initial: initialProject,
                               client: client, onCreated: onCreated)
        }
    }
}

private struct GroupCreationSheet: View {
    @Environment(\.dismiss) private var dismiss
    let kind: ChecklistGroupKind
    let projects: [WatchRow]
    let client: ChecklistClient
    let onCreated: (WatchID) -> Void

    @State private var project: WatchID?
    @State private var confirmed = false

    init(kind: ChecklistGroupKind, projects: [WatchRow], initial: WatchID?,
         client: ChecklistClient, onCreated: @escaping (WatchID) -> Void) {
        self.kind = kind
        self.projects = projects
        self.client = client
        self.onCreated = onCreated
        let current = projects.first { $0.id == initial }?.id
        let selected = current ?? (projects.count == 1 ? projects.first?.id : nil)
        _project = State(initialValue: selected)
        _confirmed = State(initialValue: selected != nil)
    }

    var body: some View {
        if confirmed, let selected = projects.first(where: { $0.id == project }) {
            let change: (() -> Void)? = projects.count > 1 ? { confirmed = false; project = nil } : nil
            GroupTextSheet(kind: kind, gateway: .init(client: client, project: selected.id.project),
                           group: nil, location: .init(title: selected.title, change: change), onCommitted: onCreated)
                .id(selected.id)
        } else {
            GroupDialog(title: "New \(kind.title)", running: false) { projectPicker }
        }
    }

    private var projectPicker: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Picker("Project", selection: $project) {
                Text("Choose a project").tag(nil as WatchID?)
                ForEach(projects) { row in Text(row.title).tag(Optional(row.id)) }
            }
            .onChange(of: project) { _, selected in confirmed = selected != nil }
            Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
        }
    }
}
