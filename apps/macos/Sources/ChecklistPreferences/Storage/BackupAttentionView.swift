import ChecklistStyle
import SwiftUI

public struct StorageBackupAttentionView: View {
    let client: StorageClient
    let open: (StorageLink) -> Void
    let refreshID: UUID?
    @State private var attention: BackupAttention?
    @State private var issue: String?
    @State private var action = StorageAction()
    @State private var readID = UUID()

    public init(client: StorageClient, refreshID: UUID? = nil, open: @escaping (StorageLink) -> Void) {
        self.client = client
        self.open = open
        self.refreshID = refreshID
    }

    public var body: some View {
        Group {
            if attention != nil || issue != nil || action.pendingCommand != nil {
                card
            }
        }
        .task(id: StorageRefresh(server: refreshID, local: readID)) { await refresh() }
        .onChange(of: action.result) { _, result in
            if result?.succeeded == true { reload() }
        }
    }

    private var card: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let attention {
                BackupAttentionCard(attention: attention, client: client, action: action, open: open, refresh: reload)
                Button("Open Storage settings") { open(.settingsStorage) }
            }
            if let issue { Text(issue).foregroundStyle(.secondary) }
            StorageActionStatus(action: action, client: client)
        }
        .checklistCard(padding: Spacing.control)
        .storageConfirmation(action, client: client)
    }

    private func reload() { readID = UUID() }

    private func refresh() async {
        do {
            let fresh = try await client.storageStatus()?.attention
            try Task.checkCancellation()
            attention = fresh
            issue = nil
        } catch where !Task.isCancelled {
            attention = nil
            issue = storageError(error)
        } catch {}
    }
}

struct BackupAttentionCard: View {
    let attention: BackupAttention
    let client: StorageClient
    let action: StorageAction
    let open: (StorageLink) -> Void
    let refresh: () -> Void
    @State private var issue: String?

    var body: some View {
        Label("Backup needs attention", systemImage: "exclamationmark.triangle")
            .checklistFont(.bodyStrong)
        Text("Backup \(attention.id) failed because required storage was missing.")
        ForEach(attention.links) { link in
            Button(link.title) { Task { await openCurrent(link.id) } }
        }
        if let issue { Text(issue).foregroundStyle(.secondary) }
        Button("Dismiss backup alert…") {
            action.ask("Dismiss backup alert?", "The backup failure stays in its server history.") { try attention.dismiss() }
        }
        .disabled(action.busy || action.pendingCommand != nil)
    }

    private func openCurrent(_ link: StorageLink) async {
        do {
            try await attention.verifyLink(link, using: client)
            open(link)
        } catch where !Task.isCancelled {
            issue = storageError(error)
            refresh()
        } catch {}
    }
}
