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
    @Environment(\.dismiss) private var dismiss
    @State private var selected: InboxEntry?

    package init(model: OwnerInboxModel, client: ChecklistClient, visible: Set<OpaqueID>) {
        (self.model, self.client, self.visible) = (model, client, visible)
    }

    private func allows(_ entry: InboxEntry) -> Bool {
        guard let project = entry.id.project else { return false }
        return model.allows(project, visible: visible)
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
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: Spacing.tight) {
                        ForEach(receipts) { entry in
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
                    }
                }.frame(width: 300)
                if let selected, allows(selected) {
                    ScrollView {
                        OwnerMediaView(entry: selected, client: client, didSend: model.invalidate)
                            .ownerDetailWidth()
                    }.id(selected.id)
                } else if model.loading {
                    ProgressView("Loading receipts…")
                } else {
                    ContentUnavailableView {
                        Label(receipts.isEmpty ? "No saved receipts" : "Select a receipt", systemImage: "doc.text")
                    }
                }
            }
        }
        .environment(\.ownerInboxReadNamespace, model.namespace)
        .padding(Spacing.section)
        .frame(width: 900, height: 640)
        .onAppear { model.showReceipts(true) }
        .onDisappear { model.showReceipts(false) }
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
                OwnerIssueBanner(issue, retry: { Task { await load() } })
            } else { ProgressView("Loading approval…") }
            Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .environment(\.ownerInboxReadNamespace, model.namespace)
        .padding(Spacing.section)
        .frame(width: 700, height: 580)
        .task(id: allowed) { await load() }
    }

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
