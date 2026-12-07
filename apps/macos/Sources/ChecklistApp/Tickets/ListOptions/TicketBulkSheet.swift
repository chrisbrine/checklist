import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

struct TicketBulkSheet: View {
    let transport: TicketBulkClient
    let projectName: String
    let mode: TicketBulkMode
    let completed: (TicketBulkReceipt) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var form = TicketBulkForm()
    @State private var options: [WatchRow] = []
    @State private var sessions: [TicketSessionChoice] = []
    @State private var next: String?
    @State private var loadingOptions = false
    @State private var sessionPage = 0
    @State private var review: TicketBulkConfirmation?
    @State private var failure: String?
    @State private var loadFailure: String?
    @State private var busy = false
    @State private var pending = false
    @State private var outstanding: PendingTicketBulk?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            Text(mode.title).checklistFont(.pageTitle)
            Text(projectName).checklistFont(.bodyStrong)
            ScrollView { content }
            footer
        }
        .padding(Spacing.section)
        .frame(width: 540)
        .interactiveDismissDisabled(busy)
        .task(id: form.kind) { await loadOptions() }
        .task(id: showingRecovery) { if showingRecovery { await loadOutstanding() } }
        .onChange(of: form) { _, _ in review = nil }
        .onChange(of: form.kind) { _, _ in
            form.group = ""; form.reason = ""
        }
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            controls
            if loadingOptions || busy { ProgressView() }
            if let loadFailure { choicesFailed(loadFailure) }
            if let failure { Text(failure).foregroundStyle(.orange) }
            if let review { result(review.preview) }
            selectedTickets
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private var selectedTickets: some View {
        if !shownTargets.isEmpty {
            DisclosureGroup("\(shownTargets.count) selected tickets") { selectionKeys }
        }
    }

    private var selectionKeys: some View {
        LazyVStack(alignment: .leading) {
            ForEach(shownTargets) { Text($0.key).checklistFont(.callout) }
        }
    }

    @ViewBuilder private var controls: some View {
        if mode.isEdit, !pending {
            operationPicker
            editFields.disabled(busy)
        } else if showingRecovery {
            if let outstanding { Text(outstanding.plan.change.summary).checklistFont(.bodyStrong) }
            Text("Check the original command. A retry uses the same ID and selection.")
        } else {
            Text("Undo checks current ticket revisions and keeps later edits, notes, and history.")
            Text("Undo does not restore cleaned files.").foregroundStyle(.secondary)
        }
    }

    private var showingRecovery: Bool { pending || mode.isRecovery }
    private var shownTargets: [TicketBulkTarget] { showingRecovery ? outstanding?.plan.targets ?? [] : mode.targets }

    private var operationPicker: some View {
        Picker("Change", selection: $form.kind) {
            ForEach(TicketBulkKind.allCases) { Text($0.rawValue).tag($0) }
        }
        .disabled(busy)
    }

    @ViewBuilder private var editFields: some View {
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
                Text("Defer").tag("defer")
                Text("Block").tag("block")
                Text("Cancel").tag("cancel")
                Text("Reopen").tag("reopen")
            }
            TextField(form.reasonRequired ? "Reason required" : "Reason (optional)", text: $form.reason, axis: .vertical)
                .textFieldStyle(.roundedBorder)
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

    private func choicesFailed(_ failure: String) -> some View {
        HStack {
            Text(failure).foregroundStyle(.orange)
            Button("Retry choices") { requestOptions(nil) }
        }
    }

    @ViewBuilder private func result(_ preview: TicketBulkPreview) -> some View {
        Text("\(preview.eligible) tickets eligible").checklistFont(.bodyStrong)
        ForEach(preview.blocked) { row in
            LabeledContent(row.key ?? "Unavailable ticket", value: row.reason ?? "This change is no longer permitted.")
                .foregroundStyle(.secondary)
        }
    }

    private var footer: some View {
        HStack {
            Button("Close") { dismiss() }.keyboardShortcut(.cancelAction).disabled(busy)
            Spacer()
            submitControls
        }
    }

    @ViewBuilder private var submitControls: some View {
        if showingRecovery {
            Button("Check result or retry", action: checkPending).disabled(busy || outstanding == nil)
        } else {
            Button("Preview", action: previewChanges).disabled(busy || loadingOptions || !canPreview)
            if let review, review.preview.eligible > 0 {
                Button(applyLabel(review.preview), action: applyChanges)
                    .buttonStyle(.borderedProminent).disabled(busy)
            }
        }
    }

    private var canPreview: Bool {
        switch mode {
        case .edit: currentChange != nil
        case .undo: true
        case .recover: false
        }
    }

    private var currentChange: TicketBulkChange? {
        if [.epic, .triage].contains(form.kind), !options.contains(where: { $0.id.id.opaqueID == form.group.opaqueID }) {
            return nil
        }
        return form.change(sessions: sessions)
    }

    private func applyLabel(_ preview: TicketBulkPreview) -> String {
        let action = mode.isEdit ? form.confirmationVerb : "Undo for"
        let noun = preview.blocked.isEmpty ? "tickets" : "eligible tickets"
        return "\(action) \(preview.eligible) \(noun)"
    }
}

extension TicketBulkSheet {
    private func previewChanges() { Task { await performPreview() } }
    private func applyChanges() { Task { await performApply() } }
    private func checkPending() { Task { await performRecovery() } }
    private func requestOptions(_ cursor: String?) { Task { await loadOptions(cursor: cursor) } }

    private func performPreview() async {
        guard !busy, !loadingOptions, canPreview else { return }
        busy = true; failure = nil; review = nil
        defer { busy = false }
        do {
            let plan = try await prepare()
            let preview = try await transport.preview(plan)
            try Task.checkCancellation()
            review = TicketBulkConfirmation(plan: plan, preview: preview)
        } catch { failure = WatchIssue(error).title }
    }

    private func prepare() async throws -> TicketBulkPlan {
        switch mode {
        case .edit(let targets):
            guard let change = currentChange else { throw ClientError.invalidRequest }
            return try .init(project: transport.project, targets: targets, change: change)
        case .undo(let receipt): return try await transport.undoPlan(receipt)
        case .recover: throw ClientError.invalidRequest
        }
    }

    private func performApply() async {
        guard !busy, let review else { return }
        busy = true; failure = nil
        defer { busy = false }
        do {
            let plan = try review.plan.restricting(to: review.preview)
            finish(try await transport.apply(plan))
        } catch {
            self.review = nil
            pending = (try? await transport.hasPending()) ?? false
            failure = mutationMessage(error)
        }
    }

    private func mutationMessage(_ error: Error) -> String {
        if case ClientError.refused(_, "BULK_CONFLICT") = error {
            return "The tickets changed after preview. Preview again to see which changes are still eligible."
        }
        if case ClientError.refused(_, "UNDO_UNAVAILABLE") = error {
            return "The original command receipt is no longer available for Undo."
        }
        return WatchIssue(error).title
    }

    private func performRecovery() async {
        guard !busy, let outstanding else { return }
        busy = true; failure = nil
        defer { busy = false }
        do {
            if let receipt = try await transport.recover(expected: outstanding.id) { finish(receipt) }
            else { failure = "There is no outstanding bulk change in this project."; pending = false }
        } catch { failure = mutationMessage(error) }
    }

    private func loadOutstanding() async {
        do {
            let saved = try await transport.pending()
            guard !Task.isCancelled, showingRecovery else { return }
            outstanding = saved
            if saved == nil { failure = "There is no outstanding bulk change in this project." }
        } catch { if !Task.isCancelled { failure = mutationMessage(error) } }
    }

    private func finish(_ receipt: TicketBulkReceipt) {
        pending = false
        completed(receipt)
        dismiss()
    }

    private func loadOptions(cursor: String? = nil) async {
        let selected = form.kind
        if cursor == nil { options = []; sessions = []; next = nil; sessionPage = 0; loadingOptions = false }
        loadFailure = nil
        guard mode.isEdit, [.tags, .assignee, .epic, .triage].contains(selected) else { return }
        loadingOptions = true
        do {
            try await readChoices(kind: selected, cursor: cursor)
            if form.kind == selected { loadingOptions = false }
        } catch {
            guard !Task.isCancelled, form.kind == selected else { return }
            loadFailure = WatchIssue(error).title
            loadingOptions = false
        }
    }

    private func readChoices(kind: TicketBulkKind, cursor: String?) async throws {
        if kind == .assignee {
            let workers = try await TicketSessionChoice.load(transport.client, project: transport.project)
            guard !Task.isCancelled, form.kind == kind else { return }
            sessions = workers
        } else {
            let page = try await TicketBulkOptionPage.read(transport.client, project: transport.project, kind: kind, cursor: cursor)
            guard !Task.isCancelled, form.kind == kind else { return }
            let known = Set(options.map(\.id))
            options.append(contentsOf: page.rows.filter { !known.contains($0.id) })
            next = page.next
        }
    }
}

enum TicketBulkMode: Identifiable {
    case edit([TicketBulkTarget])
    case undo(TicketBulkReceipt)
    case recover

    var id: String { title }

    var title: String {
        switch self {
        case .edit: "Change tickets"
        case .undo: "Undo ticket changes"
        case .recover: "Recover bulk changes"
        }
    }

    var targets: [TicketBulkTarget] {
        switch self {
        case .edit(let targets): targets
        case .undo(let receipt): receipt.targets
        case .recover: []
        }
    }

    var isEdit: Bool { if case .edit = self { true } else { false } }
    var isRecovery: Bool { if case .recover = self { true } else { false } }
}

private struct TicketBulkConfirmation {
    let plan: TicketBulkPlan
    let preview: TicketBulkPreview
}
