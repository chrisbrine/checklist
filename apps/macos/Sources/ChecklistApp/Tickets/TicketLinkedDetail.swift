import ChecklistTransport
import SwiftUI

/// Project Info owns its web view. File inspection remains a native, verified read.
struct TicketLinkedDetail: View {
    let model: WatchModel
    @Environment(\.workspaceRoutes) private var routes

    static func handles(_ destination: WatchDestination?) -> Bool {
        switch destination {
        case .project, .evidence: true
        default: false
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.none) {
            header
            Divider()
            switch model.navigation.current?.destination {
            case .project(let id): projectInfo(id)
            case .evidence(let target): evidence(target).id(target)
            default: EmptyView()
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

    private func evidence(_ target: EvidenceTarget) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if model.status != .current {
                Text(WatchIssue.stale.title)
                Button("Reconnect", action: routes.reconnect)
            } else {
                load(model.detail) { evidenceContent(target, detail: $0) }
                if needsRetry { Button("Retry read", action: model.refresh) }
            }
        }
        .padding(Spacing.section)
    }

    private func evidenceContent(_ target: EvidenceTarget, detail: WatchDetail) -> some View {
        ScrollView {
            EvidenceView(target: target, client: model.client, connected: detail.issues["Evidence"] == nil) { file in
                AnyView(DetailEvidenceInspection(file: file, name: target.name))
            }
            if let metadata = detail.sections["Evidence"] {
                DetailAttachmentMetadata(record: metadata, ticket: target.ticket)
            }
            if let issue = detail.issues["Evidence"] { Text(issue.title) }
        }
    }

    private var needsRetry: Bool {
        if case .failed = model.detail { return true }
        return model.detail.value?.issues["Evidence"] != nil
    }
}

/// Shared by the project sidebar and the file inspector.
@ViewBuilder func load<Value, Content: View>(_ state: WatchLoad<Value>, @ViewBuilder content: (Value) -> Content) -> some View {
    switch state {
    case .loading: ProgressView("Loading…").padding(12)
    case .loaded(let value): content(value)
    case .failed(let issue):
        Label(issue.title, systemImage: issue == .denied ? "lock" : "exclamationmark.circle")
            .foregroundStyle(.secondary).frame(maxWidth: .infinity, maxHeight: .infinity).padding(12)
    }
}
