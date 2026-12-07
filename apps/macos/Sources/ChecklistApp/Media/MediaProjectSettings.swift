import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct MediaProjectSettings: View {
    private let api: MediaClient
    private let writable: Bool
    private let openTicket: (WatchID) -> Void
    private let changed: () -> Void

    @State private var types: [MediaRow] = []
    @State private var loading = true
    @State private var refresh = UUID()
    @State private var reader = UUID()
    @State private var typeRead = UUID()
    @State private var issue: String?
    @State private var sheet: MediaSettingsSheet?

    package init(project: String, client: ChecklistClient, writable: Bool,
                 openTicket: @escaping (WatchID) -> Void, changed: @escaping () -> Void) {
        api = .init(client: client, project: project)
        self.writable = writable
        self.openTicket = openTicket
        self.changed = changed
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if writable { controls }
            if let issue { MediaError(message: issue) }
            if loading { ProgressView("Loading review types…") }
            else { typeList }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .task(id: refresh) { await load() }
        .sheet(item: $sheet, content: present)
    }

    private var controls: some View {
        HStack {
            Button("New review type", systemImage: "plus") { sheet = .create }
            starterMenu
        }
    }

    private var starterMenu: some View {
        Menu("Enable starter") {
            ForEach(MediaStarter.allCases) { entry in Button(entry.rawValue) { sheet = .starter(entry) } }
        }
    }

    private var typeList: some View {
        List {
            ForEach(types) { row in typeRow(row) }
            if types.isEmpty, issue == nil {
                Text("No review types").foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }

    private func typeRow(_ row: MediaRow) -> some View {
        HStack {
            LabeledContent(row.title, value: mediaTitle(row.record.text("state") ?? "draft"))
            Spacer()
            if row.record["state"].string == "retired" {
                Button("Retained rounds…") { sheet = .history(row) }
            }
            if writable { typeActions(row) }
        }
    }

    private func typeActions(_ row: MediaRow) -> some View {
        Menu("Review type") {
            if row.record["state"].string == "retired" {
                Button("Restore…") { prepare(.restore, row: row) }
            } else {
                Button("Edit definition…") { prepare(.edit, row: row) }
                Button("Review and adopt…") { prepare(.adopt, row: row) }
                Button("Retire…") { prepare(.retire, row: row) }
            }
        }
    }

    private func prepare(_ operation: MediaTypeOperation, row: MediaRow) {
        let read = UUID()
        typeRead = read
        Task { await open(operation, row: row, read: read) }
    }

    private func open(_ operation: MediaTypeOperation, row: MediaRow, read: UUID) async {
        do {
            let type = try await api.exact(.type(row.id))
            try Task.checkCancellation()
            guard typeRead == read else { return }
            sheet = try operation.sheet(for: type)
            issue = nil
        } catch where !Task.isCancelled {
            if typeRead == read { issue = ownerIssue(error) }
        } catch {}
    }

    @ViewBuilder private func present(_ choice: MediaSettingsSheet) -> some View {
        switch choice {
        case .create:
            MediaTypeEditor(api: api, existing: nil) { _ in reload() }
        case .starter(let starter):
            MediaStarterAdoptionSheet(api: api, starter: starter) { _ in reload() }
        case .edit(let type):
            MediaTypeEditor(api: api, existing: type) { _ in reload() }
        case .adopt(let type):
            MediaTypeAdoption(api: api, type: type, committed: reload)
        case .confirm(let command):
            MediaCommandDialog(api: api, command: command) { _ in reload() }
        case .history(let row):
            MediaTypeHistory(api: api, row: row, openTicket: openTicket)
        }
    }

    private func reload() {
        sheet = nil
        refresh = UUID()
        changed()
    }

    private func load() async {
        loading = true
        defer { if !Task.isCancelled { loading = false } }
        do {
            let configuration = try await ProjectMediaConfiguration.read(project: api.project, client: api.client,
                                                                         namespace: reader.uuidString)
            try Task.checkCancellation()
            types = configuration.types
            issue = nil
        } catch where !Task.isCancelled {
            types = []
            issue = ownerIssue(error)
        } catch {}
    }
}

private enum MediaSettingsSheet: Identifiable {
    case create, starter(MediaStarter), edit(WatchValue), adopt(WatchValue), confirm(MediaCommand), history(MediaRow)

    var id: String {
        switch self {
        case .create: "create"
        case .starter(let starter): "starter:\(starter.id)"
        case .edit(let type): "edit:\(type["id"].string ?? "")"
        case .adopt(let type): "adopt:\(type["id"].string ?? "")"
        case .confirm(let command): "confirm:\(command.subject)"
        case .history(let row): "history:\(row.id)"
        }
    }
}

private enum MediaTypeOperation {
    case edit, adopt, retire, restore

    func sheet(for type: WatchValue) throws -> MediaSettingsSheet {
        let restore = self == .restore
        guard (type["state"].string == "retired") == restore else { throw WatchIssue.changed }
        switch self {
        case .edit:
            return .edit(type)
        case .adopt:
            guard type["draft_revision_id"].string.opaqueID != type["adopted_revision_id"].string.opaqueID else {
                throw WatchIssue.changed
            }
            return .adopt(type)
        case .retire, .restore:
            let id = try type.requiredText("id")
            return .confirm(.init(title: restore ? "Restore review type" : "Retire review type",
                                  method: restore ? "media_type_restore" : "media_type_retire", subject: id,
                                  fields: ["type_id": .string(id), "expected_revision": .integer(try type.requiredRevision())]))
        }
    }
}

private struct MediaTypeHistory: View {
    let api: MediaClient
    let row: MediaRow
    let openTicket: (WatchID) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var refresh = UUID()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            HStack {
                Text(row.title).checklistFont(.title)
                Spacer()
                Button("Refresh") { refresh = UUID() }
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            MediaTypeWorkspace(api: api, typeID: row.id, refresh: refresh, openTicket: openTicket, historyOnly: true)
        }
        .padding(Spacing.page)
        .frame(minWidth: 700, minHeight: 500)
    }
}
