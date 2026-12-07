import ChecklistTransport
import SwiftUI

extension WatchDetailView {
    @ViewBuilder func attachments(_ id: WatchID) -> some View {
        let result = detail.sections["Attachments"] ?? .null
        let rows = result["attachments"].array + result["items"].array + result.array
        DetailAttachmentActions(ticket: id, rows: rows, client: model.client, connected: model.status == .current,
                                didChange: model.refresh)
        if let client = currentClient {
            TicketCleanupView(client: StorageClient(client, namespace: ticketStorageReader), project: id.project, ticket: id.id, didChange: model.refresh)
                .id(id)
        }
        if rows.isEmpty && detail.issues["Attachments"] == nil { Text("No attachments").foregroundStyle(.secondary) }
        ForEach(Array(rows.enumerated()), id: \.offset) { _, item in
            attachmentRow(item, ticket: id)
        }
        issue("Attachments")
    }

    private func attachmentRow(_ item: WatchValue, ticket: WatchID) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let target = EvidenceTarget(item, ticket: ticket) {
                link(.evidence(target), target.name, source: .row(.evidence(target)))
                thumbnail(target, record: item)
            }
            DetailAttachmentMetadata(record: item, ticket: ticket)
        }
    }

    @ViewBuilder private func thumbnail(_ target: EvidenceTarget, record: WatchValue) -> some View {
        if let client = currentClient {
            DetailAttachmentThumbnail(target: target, record: record, client: client) { openEvidence(target) }
                .id(target)
        }
    }
}
