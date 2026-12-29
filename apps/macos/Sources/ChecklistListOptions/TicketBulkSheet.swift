import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import ChecklistWatchCore
import SwiftUI

package struct TicketBulkSheet: View {
    let transport: TicketBulkClient
    let projectName: String
    let mode: TicketBulkMode
    let entry: CommitEntry
    let completed: (TicketBulkReceipt) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var form: TicketBulkForm
    @State private var options: [WatchRow] = []
    @State private var sessions: [TicketSessionChoice] = []
    @State private var next: String?
    @State private var loadingOptions = false
    @State private var sessionPage = 0
    @State private var review: TicketBulkConfirmation?
    @State private var failure: String?
    @State private var conflict: TicketBulkMembershipConflict?
    @State private var loadFailure: String?
    @State private var busy = false
    @State private var pending = false
    @State private var outstanding: PendingTicketBulk?
    /// The recovered selection to preview again after its apply hit a membership conflict.
    @State private var reselection: TicketBulkPlan?

    package init(
        transport: TicketBulkClient,
        projectName: String,
        mode: TicketBulkMode,
        presentation: TicketBulkPresentation = .init(),
        completed: @escaping (TicketBulkReceipt) -> Void
    ) {
        self.transport = transport
        self.projectName = projectName
        self.mode = mode
        self.entry = presentation.entry
        self.completed = completed
        _form = State(initialValue: TicketBulkForm(kind: presentation.initialKind))
    }

    package var body: some View {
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
        .onChange(of: form) { _, _ in review = nil; conflict = nil; reselection = nil }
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
            if let conflict {
                TicketBulkConflictNotice(conflict: conflict, previewAgain: previewChanges).disabled(busy || !canPreview)
            }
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
        } else if let reselection {
            Text(reselection.change.summary).checklistFont(.bodyStrong)
        } else {
            Text("Undo checks current ticket revisions and keeps later edits, notes, and history.")
            Text("Undo does not restore cleaned files.").foregroundStyle(.secondary)
        }
    }

    private var showingRecovery: Bool { (pending || mode.isRecovery) && reselection == nil }
    private var shownTargets: [TicketBulkTarget] { reselection?.targets ?? (showingRecovery ? outstanding?.plan.targets ?? [] : mode.targets) }

    private var operationPicker: some View {
        Picker("Change", selection: $form.kind) {
            ForEach(TicketBulkKind.allCases) { Text($0.rawValue).tag($0) }
        }
        .disabled(busy)
    }

    private var editFields: some View {
        TicketBulkEditFields(
            form: $form,
            options: options,
            sessions: sessions,
            next: next,
            sessionPage: $sessionPage,
            requestOptions: requestOptions
        )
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
            CommitButton("Check result or retry", key: "bulk-recover", entry: entry,
                         style: (false, false, !busy && outstanding != nil), action: checkPending)
        } else {
            CommitButton("Preview", key: "bulk-preview", entry: entry,
                         style: (false, false, !busy && !loadingOptions && canPreview), action: previewChanges)
            if let review, review.preview.eligible > 0 {
                CommitButton(applyLabel(review.preview), key: "bulk-apply", entry: entry,
                             style: (true, false, !busy), action: applyChanges)
            }
        }
    }

    private var canPreview: Bool {
        if reselection != nil { return true }
        return switch mode {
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
        let action = mode.isEdit ? form.confirmationVerb : reselection?.change.confirmationVerb ?? "Undo for"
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
        busy = true; failure = nil; review = nil; conflict = nil
        defer { busy = false }
        do {
            let plan = try await prepare()
            let preview = try await transport.preview(plan)
            try Task.checkCancellation()
            review = TicketBulkConfirmation(plan: plan, preview: preview)
        } catch { failure = bulkFailureMessage(error, isReadiness: currentChange?.isReadiness == true) }
    }

    private func prepare() async throws -> TicketBulkPlan {
        if let reselection { return reselection }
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
        busy = true; failure = nil; conflict = nil
        defer { busy = false }
        do {
            let plan = try review.plan.restricting(to: review.preview)
            finish(try await transport.apply(plan))
        } catch {
            self.review = nil
            pending = (try? await transport.hasPending()) ?? false
            if let changed = error as? TicketBulkMembershipConflict { conflict = changed }
            else { failure = bulkFailureMessage(error, isReadiness: review.plan.change.isReadiness) }
        }
    }

    private func performRecovery() async {
        guard !busy, let outstanding else { return }
        busy = true; failure = nil
        defer { busy = false }
        do {
            if let receipt = try await transport.recover(expected: outstanding.id) { finish(receipt) }
            else { failure = "There is no outstanding bulk change in this project."; pending = false }
        } catch let changed as TicketBulkMembershipConflict {
            // Nothing changed: offer a fresh preview of the recovered selection.
            pending = (try? await transport.hasPending()) ?? false
            reselection = mode.isEdit ? nil : try? outstanding.plan.reselected()
            (self.outstanding, conflict) = (nil, changed)
        } catch { failure = bulkFailureMessage(error, isReadiness: outstanding.plan.change.isReadiness) }
    }

    private func loadOutstanding() async {
        do {
            let saved = try await transport.pending()
            guard !Task.isCancelled, showingRecovery else { return }
            outstanding = saved
            if saved == nil { failure = "There is no outstanding bulk change in this project." }
        } catch { if !Task.isCancelled { failure = bulkFailureMessage(error) } }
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
