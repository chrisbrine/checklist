import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

private enum DetailDeliveryLoad {
    case waiting, loaded(DetailDeliverySnapshot), issue(WatchIssue)
}

package struct DetailDeliveryView: View {
    package struct Exact: Sendable {
        let id: OpaqueID
        let generation: OpaqueID

        package init(id: OpaqueID, generation: OpaqueID) {
            self.id = id
            self.generation = generation
        }

        func matches(_ row: WatchValue, project: OpaqueID) -> Bool {
            row["project_id"].string.opaqueID == project && row["id"].string.opaqueID == id &&
                row["recipient_authorization_generation"].string.opaqueID == generation
        }
    }

    let subject: NoteSubject
    let message: OpaqueID
    let client: ChecklistClient
    let connected: Bool
    let exact: Exact?
    @State private var expanded: Bool
    @State private var load = DetailDeliveryLoad.waiting

    package init(subject: NoteSubject, message: OpaqueID, client: ChecklistClient, connected: Bool, exact: Exact? = nil) {
        self.subject = subject
        self.message = message
        self.client = client
        self.connected = connected
        self.exact = exact
        _expanded = State(initialValue: exact != nil)
    }

    package var body: some View {
        DisclosureGroup(exact == nil ? "Delivery details" : "Linked delivery", isExpanded: $expanded) {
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
        let rows = snapshot.rows.filter { exact?.matches($0, project: subject.id.project.opaqueID) != false }
        if exact == nil && snapshot.savedForPickup { Text("Saved for pickup") }
        if rows.isEmpty && (exact != nil || !snapshot.savedForPickup) { Text("No delivery receipts") }
        if rows.isEmpty && !snapshot.timeline.isEmpty {
            timelineRows(snapshot.timeline)
        }
        ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
            VStack(alignment: .leading, spacing: Spacing.tight) {
                let name = row.text("recipient_display", "label", "recipient_session_id") ?? "Recipient"
                LabeledContent(name, value: Self.deliveryState(row))
                facts(row, fields: ["recipient_role", "push_state", "external_outcome", "created_at",
                                    "queued_at", "acknowledged_at", "addressed_at", "owner_waived_at",
                                    "native_closure_ref", "recipient_authorization_generation"])
                timelineRows(row["timeline"].array)
            }
        }
    }

    @ViewBuilder private func timelineRows(_ events: [WatchValue]) -> some View {
        if !events.isEmpty {
            VStack(alignment: .leading, spacing: 2) {
                Text("Delivery timeline").checklistFont(.captionStrong).foregroundStyle(.secondary)
                ForEach(Array(events.enumerated()), id: \.offset) { _, event in
                    Text(Self.timelineLine(event)).foregroundStyle(.secondary)
                }
            }
        }
    }

    private static func timelineLine(_ event: WatchValue) -> String {
        let summary = event.text("summary", "status", "stage") ?? "Update"
        if let stamp = event["occurred_at"].string, !stamp.isEmpty {
            return "• \(summary) (\(stamp))"
        }
        return "• \(summary)"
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
