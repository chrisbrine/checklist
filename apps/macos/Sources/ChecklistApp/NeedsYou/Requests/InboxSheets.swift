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
    let openMedia: ((String, String) -> Void)?
    @Environment(\.dismiss) private var dismiss
    @State private var selected: InboxEntry?

    package init(model: OwnerInboxModel, client: ChecklistClient, visible: Set<OpaqueID>,
                 openMedia: ((String, String) -> Void)? = nil) {
        (self.model, self.client, self.visible, self.openMedia) = (model, client, visible, openMedia)
    }

    private func allows(_ entry: InboxEntry) -> Bool {
        guard let project = entry.id.project else { return false }
        return model.allows(project, visible: visible)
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
                MediaReceiptDetail(entry: selected, client: client, didSend: model.invalidate,
                                   openMedia: openMedia.map { open in
                                       { project, item in dismiss(); open(project, item) }
                                   })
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
    let openMedia: ((String, String) -> Void)?
    @StateObject private var deskBox: RetainedState<MediaRoundDesk>
    @State private var busy = false
    @State private var checked = false
    @State private var issue: String?

    package init(entry: InboxEntry, client: ChecklistClient, didSend: @escaping () -> Void,
                 openMedia: ((String, String) -> Void)? = nil) {
        (self.entry, self.client, self.didSend, self.openMedia) = (entry, client, didSend, openMedia)
        let round = WatchID(entry.id.project ?? "", entry.record["round_id"].string ?? "")
        _deskBox = StateObject(wrappedValue: RetainedState(.of(client, round)))
    }

    private var desk: MediaRoundDesk { deskBox.value }
    private var state: MediaCardState { desk.state(entry) }
    private var isBusy: Bool { busy || state.isBusy }
    private var reasons: [String] { [issue].compactMap { $0 } + state.problems }
    private var roundDeleted: Bool { state.issue == ownerIssue(MediaDecisionIssue.roundDeleted) }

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
            OwnerReceiptView(result: decision, title: "Decision", waiting: MediaDecisionIssue.waiting) {
                press { await checkReceipt() }
            }
            if case .committed(_, let data) = decision {
                facts(data, fields: ["target_id", "disposition"])
                if state.decision.isReceipt {
                    Button("Acknowledge receipt") { press { await desk.settle(state) } }.disabled(isBusy)
                }
            } else if case .unknown(let sent) = state.decision, let choice = sent.choice {
                Text(MediaDecisionStep.title(choice.disposition))
                if !choice.note.isEmpty { Text(choice.note) }
                if let winner = choice.winner { Text(winner) }
            }
        } else if reasons.isEmpty, !checked {
            ProgressView("Checking receipt…")
        }
    }

    @ViewBuilder private var controls: some View {
        HStack(spacing: Spacing.control) {
            if !state.decision.isUnknown {
                Button("Check receipt") { press { await checkReceipt() } }.disabled(isBusy)
            }
            if let openMedia, let project = entry.id.project, !roundDeleted {
                Button("Open in Media review") { openMedia(project, entry.id.id) }.disabled(isBusy)
            }
        }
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
