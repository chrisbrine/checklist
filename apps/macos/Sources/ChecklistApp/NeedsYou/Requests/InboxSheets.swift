import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

/// Only local decision receipts enter this sheet. Acknowledging one removes its row,
/// while the owner can still read the confirmation until they close it.
package struct InboxMediaReceipts: View {
    let model: OwnerInboxModel
    let client: ChecklistClient
    let visible: Set<OpaqueID>
    let openMedia: ((String, String, String?) -> Void)?
    @Environment(\.dismiss) private var dismiss
    @State private var selected: InboxEntry?

    package init(model: OwnerInboxModel, client: ChecklistClient, visible: Set<OpaqueID>,
                 openMedia: ((String, String, String?) -> Void)? = nil) {
        (self.model, self.client, self.visible, self.openMedia) = (model, client, visible, openMedia)
    }

    private func allows(_ entry: InboxEntry) -> Bool {
        guard let project = entry.id.project else { return false }
        return model.allows(project, visible: visible)
    }

    private var openInMedia: ((String, String, String?) -> Void)? {
        guard let openMedia else { return nil }
        return { project, item, round in
            dismiss()
            openMedia(project, item, round)
        }
    }

    private func receiptRow(_ entry: InboxEntry) -> some View {
        Button { selected = entry } label: {
            Text(entry.title)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(Spacing.control)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .background(selected?.id == entry.id ? Color.accentColor.opacity(0.15) : Color.clear)
        .accessibilityAddTraits(selected?.id == entry.id ? .isSelected : [])
    }

    private func receiptList(_ receipts: [InboxEntry]) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.tight) {
                ForEach(receipts) { entry in
                    receiptRow(entry)
                }
            }
        }.frame(width: 300)
    }

    @ViewBuilder private func receiptDetail(empty: Bool) -> some View {
        if let selected, allows(selected) {
            ScrollView {
                MediaReceiptDetail(entry: selected, client: client, didSend: model.invalidate, openMedia: openInMedia)
                    .ownerDetailWidth()
            }.id(selected.id)
        } else if model.loading {
            ProgressView("Loading receipts…")
        } else {
            ContentUnavailableView {
                Label(empty ? "No saved receipts" : "Select a receipt", systemImage: "doc.text")
            }
        }
    }

    package var body: some View {
        let receipts = model.mediaHistory.filter(allows)
        VStack {
            HStack {
                heading("Media receipts")
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            if let issue = model.issue { OwnerIssueBanner(issue, retry: model.invalidate) }
            HStack {
                receiptList(receipts)
                receiptDetail(empty: receipts.isEmpty)
            }
        }
        .environment(\.ownerInboxReadNamespace, model.namespace)
        .padding(Spacing.section)
        .frame(width: 900, height: 640)
        .onAppear { model.showReceipts(true) }
        .onDisappear { model.showReceipts(false) }
    }
}

/// Shows a local media decision receipt or pending recovery state, routing live review and retry actions to shared Media review.
package struct MediaReceiptDetail: View {
    @Environment(\.ownerInboxReadNamespace) private var readNamespace
    let entry: InboxEntry
    let client: ChecklistClient
    let didSend: () -> Void
    let openMedia: ((String, String, String?) -> Void)?
    @StateObject private var deskBox: RetainedState<MediaRoundDesk>
    @State private var busy = false
    @State private var checked = false
    @State private var issue: String?

    package init(entry: InboxEntry, client: ChecklistClient, didSend: @escaping () -> Void,
                 openMedia: ((String, String, String?) -> Void)? = nil) {
        (self.entry, self.client, self.didSend, self.openMedia) = (entry, client, didSend, openMedia)
        let round = WatchID(entry.id.project ?? "", entry.record["round_id"].string ?? "")
        _deskBox = StateObject(wrappedValue: RetainedState(.of(client, round)))
    }

    private var desk: MediaRoundDesk { deskBox.value }
    private var state: MediaCardState { desk.state(entry) }
    private var isBusy: Bool { busy || state.isBusy }
    private var reasons: [String] { [issue].compactMap { $0 } + state.problems }
    private var roundDeleted: Bool { state.issue == ownerIssue(MediaDecisionIssue.roundDeleted) }

    private var mediaRoundID: String? {
        guard let round = entry.record["round_id"].string, !round.isEmpty else { return nil }
        return round
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            ForEach(reasons, id: \.self) { OwnerIssueBanner($0) }
            receiptBody
            controls
        }
        .onAppear { desk.open(state, isCard: false) }
        .onDisappear { desk.close(state, isCard: false, didSend: didSend) }
        .task { await checkReceipt() }
        .onChange(of: state.chances) { Task { await checkReceipt() } }
        .onChange(of: state.changes) { didSend() }
    }

    @ViewBuilder private var receiptBody: some View {
        if let decision = state.decision.result {
            OwnerReceiptView(result: decision, title: "Decision", waiting: MediaDecisionIssue.waiting, recover: checkPressed)
            decisionDetails(decision)
        } else if isBusy || (reasons.isEmpty && !checked) {
            ProgressView("Checking receipt…")
        } else if reasons.isEmpty {
            Text("No pending receipt remains for this item.").foregroundStyle(.secondary)
        }
    }

    @ViewBuilder private func decisionDetails(_ decision: OwnerResult) -> some View {
        if case .committed(_, let data) = decision {
            committedDetails(data)
        } else if case .unknown(let sent) = state.decision, let choice = sent.choice {
            unknownDetails(choice)
        }
    }

    @ViewBuilder private func committedDetails(_ data: WatchValue) -> some View {
        facts(data, fields: ["target_id", "disposition"])
        if state.decision.isReceipt {
            Button("Acknowledge receipt", action: settlePressed).disabled(isBusy)
        }
    }

    @ViewBuilder private func unknownDetails(_ choice: MediaDecisionConfirmation) -> some View {
        Text(MediaDecisionStep.title(choice.disposition))
        if !choice.note.isEmpty { Text(choice.note) }
        if let winner = choice.winner { Text(winner) }
    }

    @ViewBuilder private var controls: some View {
        HStack(spacing: Spacing.control) {
            if !state.decision.isUnknown {
                Button("Check receipt", action: checkPressed).disabled(isBusy)
            }
            if openMedia != nil, entry.id.project != nil, !roundDeleted {
                Button("Open in Media review", action: openMediaPressed).disabled(isBusy)
            }
        }
    }

    private func checkPressed() { press { await checkReceipt() } }
    private func settlePressed() { press { await desk.settle(state) } }

    private func openMediaPressed() {
        guard let openMedia, let project = entry.id.project else { return }
        openMedia(project, entry.id.id, mediaRoundID)
    }

    private func press(_ step: @escaping @MainActor () async -> Void) {
        (issue, state.issue) = (nil, nil)
        Task { await step() }
    }

    @MainActor private func checkReceipt() async {
        guard !busy else { return }
        (busy, issue) = (true, nil)
        defer { busy = false; checked = true }
        for namespace in sequence(first: readNamespace, next: { _ in .some(UUID().uuidString) }) {
            do {
                try await OwnerReadNamespace.$current.withValue(namespace) { try await desk.refresh(state) }
                return
            } catch is CancellationError where !Task.isCancelled { continue }
            catch { issue = error is CancellationError ? nil : ownerIssue(error); return }
        }
    }
}

/// Approval links are resolved by the owner client. Key material never enters the shared page.
package struct InboxApproval: View {
    let target: OwnerInboxTarget
    let model: OwnerInboxModel
    let client: ChecklistClient
    let visible: Set<OpaqueID>
    @Environment(\.dismiss) private var dismiss
    @State private var entry: InboxEntry?
    @State private var issue: String?

    package init(target: OwnerInboxTarget, model: OwnerInboxModel, client: ChecklistClient, visible: Set<OpaqueID>) {
        (self.target, self.model, self.client, self.visible) = (target, model, client, visible)
    }

    private var allowed: Bool {
        guard target.isApproval, let project = target.id.project else { return false }
        return model.allows(project, visible: visible)
    }

    package var body: some View {
        VStack {
            if !allowed {
                ContentUnavailableView("Approval unavailable", systemImage: "lock")
            } else if let entry {
                ScrollView {
                    OwnerApprovalView(entry: entry, client: client, didSend: model.invalidate)
                        .ownerDetailWidth()
                }
            } else if let issue {
                OwnerIssueBanner(issue, retry: retry)
            } else { ProgressView("Loading approval…") }
            Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .environment(\.ownerInboxReadNamespace, model.namespace)
        .padding(Spacing.section)
        .frame(width: 700, height: 580)
        .task(id: allowed) { await load() }
    }

    private func retry() { Task { await load() } }

    private func load() async {
        (entry, issue) = (nil, nil)
        guard allowed else { return }
        do {
            let item = try await OwnerInboxPage.exact(client, id: target.id, status: .open, namespace: model.namespace)
            try Task.checkCancellation()
            entry = item
        } catch {
            if !Task.isCancelled { issue = ownerIssue(error) }
        }
    }
}
