import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

package struct DetailAttachmentLinkEditor: View {
    let link: DetailAttachmentLink
    let client: ChecklistClient
    let entry: CommitEntry
    let didChange: () -> Void

    @State private var update: DetailAttachmentUpdate
    @State private var pending: String?
    @State private var scope: InstallationScope?
    @State private var busy = false
    @State private var confirm = false
    @State private var issue: String?
    @State private var receipt: String?

    package init(
        link: DetailAttachmentLink,
        client: ChecklistClient,
        entry: CommitEntry = .native,
        initialAction: DetailAttachmentUpdate.Action? = nil,
        didChange: @escaping () -> Void
    ) {
        self.link = link
        self.client = client
        self.entry = entry
        self.didChange = didChange
        let chosen = initialAction.flatMap { link.actions.contains($0) ? $0 : nil } ?? .describe
        _update = State(initialValue: .init(
            action: chosen, description: link.record["description"].string ?? "", revision: link.revision
        ))
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            heading(link.title)
            facts(link.record, fields: ["description", "mode", "availability", "revision", "size", "sha256", "keep_original", "unlinked"])
            form.disabled(busy || pending != nil || receipt != nil)
            if let issue { Text(issue).foregroundStyle(Color.checklistSecondaryText) }
            if let receipt {
                Text("Attachment updated · \(receipt)").checklistFont(.caption).textSelection(.enabled)
            } else { controls }
        }
        .task { await restore() }
        .onChange(of: update.action) { _, _ in confirm = false }
        .confirmationDialog(
            update.action.label + "?",
            isPresented: Binding(get: { entry == .native && confirm }, set: { confirm = $0 }),
            titleVisibility: .visible
        ) {
            Button("Sign and apply", role: update.action == .unlink ? .destructive : nil, action: applyPressed)
        }
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Picker("Change", selection: $update.action) {
                ForEach(link.actions, id: \.self) { Text($0.label).tag($0) }
            }
            if update.action == .describe {
                TextField("Description", text: $update.description, axis: .vertical)
                    .textFieldStyle(.roundedBorder).lineLimit(3...8)
            }
        }
    }

    @ViewBuilder private var controls: some View {
        if pending != nil {
            CommitButton("Check or retry saved update", key: "attachment-retry", entry: entry,
                         style: (false, false, !busy), action: applyPressed)
        } else if entry == .page && confirm {
            pageConfirmControls
        } else {
            Button("Review change") { confirm = true }
                .buttonStyle(.borderedProminent).disabled(busy || scope == nil || !update.valid)
        }
    }

    private var pageConfirmControls: some View {
        let canApply = !busy && scope != nil && update.valid
        return HStack(spacing: Spacing.small) {
            Text(verbatim: update.action.label + "?").checklistFont(.caption)
            Button("Cancel") { confirm = false }.disabled(busy)
            CommitButton("Sign and apply", key: "attachment-apply", entry: .page,
                         style: (true, update.action == .unlink, canApply), action: applyPressed)
        }
    }

    private func applyPressed() { Task { await apply() } }

    private func restore() async {
        do {
            scope = try await client.currentScope()
            guard let entry = try await client.featureCommand(for: link.journal) else { return }
            pending = entry.id
            guard let content = entry.content else { throw ClientError.invalidResponse }
            update = try JSONDecoder().decode(DetailAttachmentUpdate.self, from: content)
        } catch { issue = ownerIssue(error) }
    }

    private func apply() async {
        guard !busy else { return }
        confirm = false
        busy = true
        defer { busy = false }
        do {
            issue = nil
            try await restoreBeforeSend()
            let result = try await execute()
            pending = result.id
            if case .committed(let id, let row) = result {
                guard let changed = DetailAttachmentLink(row, ticket: link.ticket), changed.id == link.id,
                      changed.revision > update.revision else { throw ClientError.invalidResponse }
                try await client.retireFeature(link.journal, commandID: id)
                pending = nil
                receipt = id
                didChange()
            }
        } catch {
            issue = ownerIssue(error)
            if let entry = try? await client.featureCommand(for: link.journal) { pending = entry.id }
            else { pending = nil }
        }
    }

    private func restoreBeforeSend() async throws {
        if let entry = try await client.featureCommand(for: link.journal) {
            guard let content = entry.content else { throw ClientError.invalidResponse }
            let wasShown = pending.opaqueID == entry.id.opaqueID
            pending = entry.id
            update = try JSONDecoder().decode(DetailAttachmentUpdate.self, from: content)
            guard wasShown else { throw WatchIssue.changed }
        }
    }

    private func execute() async throws -> OwnerResult {
        let action = try update.ownerAction(on: link, using: client)
        guard let scope, try await client.currentScope() == scope else { throw ClientError.stale }
        if let pending {
            return try await action.retry(pending, using: client, scope: scope, feature: link.journal)
        }
        return try await action.send(using: client, scope: scope,
                                     feature: .init(scope: link.journal, content: JSONEncoder().encode(update)))
    }
}
