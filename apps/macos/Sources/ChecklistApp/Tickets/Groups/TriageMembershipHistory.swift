import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct TriageMembershipHistory: View {
    let id: WatchID
    let record: WatchValue
    let onOpen: (WatchID) -> Void

    package init(id: WatchID, record: WatchValue, onOpen: @escaping (WatchID) -> Void) {
        self.id = id
        self.record = record
        self.onOpen = onOpen
    }

    package var body: some View {
        if !intervals.isEmpty {
            DisclosureGroup("Prior membership", content: intervalRows)
        }
    }

    private func intervalRows() -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            ForEach(intervals) { interval in row(interval) }
        }
        .padding(.top, Spacing.small)
    }

    private var intervals: [TriageMembershipInterval] {
        var seen: Set<OpaqueID> = []
        return record["membership_history"].array.compactMap { TriageMembershipInterval($0, in: id) }
            .filter { seen.insert($0.id).inserted }
    }

    private func row(_ interval: TriageMembershipInterval) -> some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            Button(interval.label) { onOpen(interval.ticket) }.buttonStyle(.link)
            if let date = interval.joined { LabeledContent("Joined", value: date) }
            LabeledContent("Left", value: interval.exited)
            if let reason = interval.reason { LabeledContent("Reason", value: reason) }
            if let actor = interval.actor { LabeledContent("Recorded by", value: actor) }
        }
        .checklistFont(.caption)
    }
}

private struct TriageMembershipInterval: Identifiable {
    let id: OpaqueID
    let ticket: WatchID
    let label: String
    let joined: String?
    let exited: String
    let actor: String?
    let reason: String?

    init?(_ row: WatchValue, in triage: WatchID) {
        guard row["project_id"].string.opaqueID == triage.project.opaqueID,
              row["triage_id"].string.opaqueID == triage.id.opaqueID,
              let interval = row.text("id"), let ticket = row.text("task_id"),
              let exited = row["exit"].text("exited_at") ?? row.text("exited_at") else { return nil }
        id = interval.opaqueID
        self.ticket = WatchID(triage.project, ticket)
        label = row.text("task_key") ?? ticket
        joined = row.text("joined_at")
        self.exited = exited
        reason = row["exit"].text("reason") ?? row.text("exited_reason", "exit_reason")
        actor = row["exit"].text("actor_display", "actor") ?? row.text("actor_display", "actor")
    }
}
