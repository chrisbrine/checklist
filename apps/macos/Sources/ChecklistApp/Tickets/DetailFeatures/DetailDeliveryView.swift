import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

private enum DetailDeliveryLoad {
    case waiting, loaded(DetailDeliverySnapshot), issue(WatchIssue)
}

struct DetailDeliveryView: View {
    let subject: NoteSubject
    let message: OpaqueID
    let client: ChecklistClient
    let connected: Bool
    @State private var expanded = false
    @State private var load = DetailDeliveryLoad.waiting

    var body: some View {
        DisclosureGroup("Delivery details", isExpanded: $expanded) {
            if expanded { receipts }
        }
        .checklistFont(.caption)
        .task(id: expanded && connected) { await refresh() }
    }

    @ViewBuilder private var receipts: some View {
        if !connected {
            Text("Delivery receipts are unavailable offline.").foregroundStyle(.secondary)
        } else {
            switch load {
            case .waiting: ProgressView().accessibilityLabel("Loading delivery receipts")
            case .loaded(let value): deliveryRows(value)
            case .issue(let issue): Text(issue.title).foregroundStyle(Color.checklistSecondaryText)
            }
            Button("Refresh receipts", systemImage: "arrow.clockwise", action: refreshPressed)
        }
    }

    @ViewBuilder private func deliveryRows(_ snapshot: DetailDeliverySnapshot) -> some View {
        if snapshot.savedForPickup { Text("Saved for pickup") }
        if snapshot.rows.isEmpty && !snapshot.savedForPickup { Text("No delivery receipts") }
        ForEach(Array(snapshot.rows.enumerated()), id: \.offset) { _, row in
            VStack(alignment: .leading, spacing: Spacing.tight) {
                let name = row.text("recipient_display", "label", "recipient_session_id") ?? "Recipient"
                LabeledContent(name, value: Self.deliveryState(row))
                facts(row, fields: ["recipient_role", "push_state", "created_at", "queued_at", "acknowledged_at",
                                    "owner_waived_at", "native_closure_ref", "recipient_authorization_generation"])
            }
        }
    }

    static func deliveryState(_ row: WatchValue) -> String {
        switch row["state"].string {
        case "acknowledged": "Acknowledged"
        case "queued": "Queued"
        case "pending": "Pending"
        case "saved_for_pickup", "pickup_pending": "Saved for pickup"
        case "not_delivered_binding_stale": "Delivery unavailable"
        case .some(let state): label(state)
        default: "Status unavailable"
        }
    }

    private func refreshPressed() { Task { await refresh() } }

    private func refresh() async {
        load = .waiting
        guard expanded, connected else { return }
        do {
            let result = try await DetailDeliverySnapshot.read(client, subject: subject, message: message)
            try Task.checkCancellation()
            load = .loaded(result)
        } catch is CancellationError { return }
        catch { if !Task.isCancelled { load = .issue(WatchIssue(error)) } }
    }
}
