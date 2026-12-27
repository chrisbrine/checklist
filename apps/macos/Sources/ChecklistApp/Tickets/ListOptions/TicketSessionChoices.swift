import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct TicketSessionChoice: Identifiable, Equatable, Sendable {
    package let id: WatchID
    package let provider: String
    package let label: String

    package init?(_ row: WatchValue, project: String) {
        guard row["project_id"].string.opaqueID == project.opaqueID, row["state"].string == "active",
              let id = row["id"].string, !id.isEmpty, let provider = row["provider"].string,
              !provider.isEmpty else { return nil }
        self.id = .init(project, id)
        self.provider = provider
        label = row.text("label") ?? provider.capitalized
    }

    package static func load(_ client: ChecklistClient, project: String) async throws -> [Self] {
        let data = try await client.ownerRead(["v1", "projects", project, "sessions"], project: project)
        return try data.requireArray("sessions").compactMap { Self($0, project: project) }
    }
}

enum TicketAssigneeRole: String, Identifiable, CaseIterable {
    case planned = "Planned assignee"
    case actual = "Current handler"

    var id: Self { self }

    var property: WritableKeyPath<WatchQuery, String?> {
        switch self {
        case .planned: \.plannedAssignee
        case .actual: \.actualAssignee
        }
    }
}

struct TicketAssigneePicker: View {
    let model: WatchModel
    let initialRole: TicketAssigneeRole
    let select: (TicketSessionChoice, TicketAssigneeRole) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var project: WatchID?
    @State private var role = TicketAssigneeRole.planned
    @State private var sessions: [TicketSessionChoice] = []
    @State private var page = 0
    @State private var loading = false
    @State private var failure: String?
    @State private var retry = UUID()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Choose a worker").checklistFont(.pageTitle)
            Picker("Filter", selection: $role) {
                ForEach(TicketAssigneeRole.allCases) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            projectPicker
            sessionList
            Button("Close", action: { dismiss() }).keyboardShortcut(.cancelAction)
        }
        .padding(Spacing.section)
        .frame(width: 430)
        .onAppear { role = initialRole; project = model.selectedProject }
        .task(id: PageRead(project: project, available: available, attempt: retry)) { await load() }
    }

    private var projectPicker: some View {
        Picker("Project", selection: $project) {
            Text("Choose a project").tag(Optional<WatchID>.none)
            ForEach(model.projects.value ?? []) { Text($0.title).tag(Optional($0.id)) }
        }
    }

    @ViewBuilder private var sessionList: some View {
        if !available, project != nil {
            Text("This project is unavailable.").foregroundStyle(.secondary)
        } else if loading {
            ProgressView("Loading workers…")
        } else if let failure {
            Text(failure).foregroundStyle(.secondary)
            Button("Retry") { retry = UUID() }
        } else if project == nil {
            Text("Choose the worker’s project.").foregroundStyle(.secondary)
        } else if sessions.isEmpty {
            Text("No active workers in this project.").foregroundStyle(.secondary)
        } else {
            pageRows
            navigation
        }
    }

    private var available: Bool {
        guard model.status == .current, let project else { return false }
        return model.projects.value?.contains { $0.id == project } == true
    }

    private var pageRows: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Spacing.control) {
                ForEach(sessions.dropFirst(page * 20).prefix(20)) { session in workerButton(session) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .frame(maxHeight: 280)
    }

    private func workerButton(_ session: TicketSessionChoice) -> some View {
        Button(session.label) { select(session, role); dismiss() }
    }

    private var navigation: some View {
        HStack {
            Button("Previous") { page -= 1 }.disabled(page == 0)
            Button("More workers") { page += 1 }.disabled((page + 1) * 20 >= sessions.count)
        }
    }

    private func load() async {
        sessions = []; page = 0; failure = nil; loading = false
        guard available, let target = project, let client = model.client else { return }
        loading = true
        do {
            let current = try await TicketSessionChoice.load(client, project: target.project)
            try Task.checkCancellation()
            guard available, project == target, model.client === client else { return }
            sessions = current
            loading = false
        } catch {
            guard !Task.isCancelled, project == target, model.client === client else { return }
            failure = WatchIssue(error).title
            loading = false
        }
    }
}

private struct PageRead: Equatable {
    let project: WatchID?
    let available: Bool
    let attempt: UUID
}
