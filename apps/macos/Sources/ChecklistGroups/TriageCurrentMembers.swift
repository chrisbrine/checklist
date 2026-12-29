import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct TriageCurrentMembers: View {
    let id: WatchID
    let record: WatchValue
    let client: ChecklistClient
    let invalidation: UUID?
    let onOpen: ((WatchID) -> Void)?

    @State private var members: [CurrentTriageMember]?
    @State private var loadedID: WatchID?
    @State private var issue: String?

    package init(id: WatchID, record: WatchValue, client: ChecklistClient,
                 invalidation: UUID? = nil, onOpen: ((WatchID) -> Void)?) {
        self.id = id
        self.record = record
        self.client = client
        self.invalidation = invalidation
        self.onOpen = onOpen
    }

    package var body: some View {
        section("Current members") { memberContent }
            .task(id: GroupDetailRefresh(id: id, revision: record["revision"].integer, invalidation: invalidation)) {
                await load()
            }
    }

    @ViewBuilder private var memberContent: some View {
        if let members { memberRows(members) }
        else if let issue {
            Text(issue).foregroundStyle(Color.checklistSecondaryText)
            Button("Retry members") { Task { await load() } }
        } else { ProgressView("Loading members") }
    }

    @ViewBuilder private func memberRows(_ rows: [CurrentTriageMember]) -> some View {
        if rows.isEmpty {
            Text("No current members").foregroundStyle(Color.checklistSecondaryText)
        } else {
            ForEach(rows) { row in memberRow(row) }
        }
    }

    private func memberRow(_ row: CurrentTriageMember) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            if let onOpen {
                Button(row.ticket.label) { onOpen(row.ticket.id) }.buttonStyle(.link)
            } else {
                Text(row.ticket.label).checklistFont(.bodyStrong)
            }
            let details = [row.ticket.value.text("status_name", "status_category"),
                           row.interval.text("joined_at").map { "Joined " + $0 },
                           row.interval.text("join_reason")].compactMap { $0 }
            if !details.isEmpty {
                Text(details.joined(separator: " · "))
                    .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
            if let reason = WatchRow(row.ticket.value, project: id.project)?.statusReason {
                Text(reason).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
            if let active = ActiveAttemptText(row.ticket.value) {
                ActiveAttemptLine(wait: active.wait, progress: active.progress, label: active.accessibilityLabel)
            }
        }
    }

    private func load() async {
        if loadedID != id { members = nil }
        issue = nil
        do {
            let triage = try GroupRecord(kind: .triage, id: id, value: record)
            let gateway = GroupGateway(client: client, project: id.project)
            let tickets = try await gateway.memberSummaries(of: triage)
            try Task.checkCancellation()
            let intervals = try triage.value.requireArray("members")
            members = try Self.resolve(tickets, intervals: intervals)
            loadedID = id
        } catch is CancellationError {
        } catch { issue = GroupOperationError.message(error) }
    }

    private static func resolve(_ tickets: [GroupTicket], intervals: [WatchValue]) throws -> [CurrentTriageMember] {
        guard tickets.count == intervals.count else { throw ClientError.stale }
        let byID = Dictionary(uniqueKeysWithValues: tickets.map { ($0.id.id.opaqueID, $0) })
        var ids: Set<OpaqueID> = []
        return try intervals.map { interval in
            let id = try interval.requiredText("task_id").opaqueID
            guard let ticket = byID[id], ids.insert(id).inserted else { throw ClientError.stale }
            return CurrentTriageMember(ticket: ticket, interval: interval)
        }
    }
}

private struct CurrentTriageMember: Identifiable {
    let ticket: GroupTicket
    let interval: WatchValue
    var id: WatchID { ticket.id }
}
