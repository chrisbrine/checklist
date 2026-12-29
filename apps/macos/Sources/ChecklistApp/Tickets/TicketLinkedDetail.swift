import ChecklistTransport
import SwiftUI

/// Project Info owns its web view.
struct TicketLinkedDetail: View {
    let model: WatchModel
    @Environment(\.workspaceRoutes) private var routes

    static func handles(_ destination: WatchDestination?) -> Bool {
        if case .project = destination { return true }
        return false
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.none) {
            header
            Divider()
            if case .project(let id) = model.navigation.current?.destination {
                projectInfo(id)
            }
        }
    }

    private var header: some View {
        HStack {
            if model.navigation.entries.count > 1 {
                Button("Back", systemImage: "chevron.left", action: model.back)
                    .keyboardShortcut("[", modifiers: .command)
            }
            Spacer()
            Button("Close", systemImage: "xmark", action: model.close)
                .keyboardShortcut(.cancelAction)
        }
        .padding(Spacing.control)
    }

    @ViewBuilder private func projectInfo(_ id: WatchID) -> some View {
        if let row = model.projects.value?.first(where: { $0.id == id }) {
            let bridge = WorkspaceDeskBridge.projectInfo(watcher: model, close: model.close,
                settings: { routes.open(.projectSettings(WatchID($0, $0))) }, refresh: model.refresh)
            ProjectInfoPlace(project: WorkspacePageRegistry.project(row),
                preference: routes.state?.workspacePages.projectInfo,
                host: (model.status == .current ? model.client : nil, routes.runtime?.connection.desktopEvents),
                bridge: bridge)
        } else {
            ContentUnavailableView("Project unavailable", systemImage: "folder.badge.questionmark")
        }
    }
}

/// Shared by the project sidebar.
@ViewBuilder func load<Value, Content: View>(_ state: WatchLoad<Value>, @ViewBuilder content: (Value) -> Content) -> some View {
    switch state {
    case .loading: ProgressView("Loading…").padding(12)
    case .loaded(let value): content(value)
    case .failed(let issue):
        Label(issue.title, systemImage: issue == .denied ? "lock" : "exclamationmark.circle")
            .foregroundStyle(.secondary).frame(maxWidth: .infinity, maxHeight: .infinity).padding(12)
    }
}
