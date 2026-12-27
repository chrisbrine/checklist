import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import ChecklistWatchCore
import SwiftUI

package struct TicketBulkPresentation: Equatable, Sendable {
    package var initialKind: TicketBulkKind
    package var entry: CommitEntry

    package init(initialKind: TicketBulkKind = .status, entry: CommitEntry = .native) {
        self.initialKind = initialKind
        self.entry = entry
    }
}

struct TicketBulkEditFields: View {
    @Binding var form: TicketBulkForm
    let options: [WatchRow]
    let sessions: [TicketSessionChoice]
    let next: String?
    @Binding var sessionPage: Int
    let requestOptions: (String?) -> Void

    var body: some View {
        switch form.kind {
        case .status: statusFields
        case .tags: tagFields
        case .assignee: assigneeFields
        case .epic, .triage: groupFields
        case .archive: archiveFields
        }
    }

    private var statusFields: some View {
        VStack(alignment: .leading) {
            Picker("Status action", selection: $form.status) {
                Text("Queue").tag("queue")
                Text("Mark Ready").tag("ready")
                Text("Back to Draft").tag("draft")
                Text("Defer").tag("defer")
                Text("Block").tag("block")
                Text("Cancel").tag("cancel")
                Text("Reopen").tag("reopen")
            }
            if !form.isReadinessStatus {
                TextField(form.reasonRequired ? "Reason required" : "Reason (optional)", text: $form.reason, axis: .vertical)
                    .textFieldStyle(.roundedBorder)
            }
        }
    }

    private var tagFields: some View {
        VStack(alignment: .leading) {
            Picker("Tag action", selection: $form.removingTags) {
                Text("Add").tag(false)
                Text("Remove").tag(true)
            }
            .pickerStyle(.segmented)
            ForEach(options) { row in
                Toggle(row.title, isOn: tagSelection(row))
            }
        }
    }

    private func tagSelection(_ row: WatchRow) -> Binding<Bool> {
        let id = row.id.id.opaqueID
        return Binding(get: { form.tags.contains(id) }, set: { selected in
            if selected { form.tags.insert(id) }
            else { form.tags.remove(id) }
        })
    }

    private var assigneeFields: some View {
        VStack(alignment: .leading) {
            Picker("Assign to", selection: $form.assignee) {
                Text("Unassigned").tag("unassigned")
                Text("You").tag("human")
                if let chosenSession, !pagedSessions.contains(chosenSession) { workerOption(chosenSession) }
                ForEach(pagedSessions) { workerOption($0) }
            }
            if sessions.count > 20 { sessionPages }
            TextField("Assignment reason", text: $form.reason, axis: .vertical).textFieldStyle(.roundedBorder)
        }
    }

    private var pagedSessions: ArraySlice<TicketSessionChoice> { sessions.dropFirst(sessionPage * 20).prefix(20) }
    private var chosenSession: TicketSessionChoice? { sessions.first { $0.id.id.opaqueID == form.assignee.opaqueID } }

    private func workerOption(_ worker: TicketSessionChoice) -> some View {
        Text(worker.label).tag(worker.id.id)
    }

    private var sessionPages: some View {
        HStack {
            Button("Previous workers") { sessionPage -= 1 }.disabled(sessionPage == 0)
            Button("More workers") { sessionPage += 1 }.disabled((sessionPage + 1) * 20 >= sessions.count)
        }
    }

    private var groupFields: some View {
        VStack(alignment: .leading) {
            if form.kind == .triage {
                Picker("Triage action", selection: $form.triageAction) {
                    Text("Add").tag("add")
                    Text("Remove").tag("remove")
                }
                .pickerStyle(.segmented)
            }
            Picker(form.kind.rawValue, selection: $form.group) {
                Text("Choose").tag("")
                ForEach(options) { Text($0.title).tag($0.id.id) }
            }
            if let next { Button("More choices") { requestOptions(next) } }
        }
    }

    private var archiveFields: some View {
        VStack(alignment: .leading) {
            Picker("Archive action", selection: $form.archiveAction) {
                Text("Archive").tag("archive")
                Text("Unarchive").tag("unarchive")
            }
            .pickerStyle(.segmented)
            Text("Archiving here keeps stored files. Unarchive does not restore files already cleaned.")
                .checklistFont(.callout).foregroundStyle(.secondary)
        }
    }
}
