import ChecklistOwner
import ChecklistStyle
import SwiftUI

package struct AgentDeliveryStatus: View {
    let evidence: AgentDeliveryEvidence

    package init(_ evidence: AgentDeliveryEvidence) { self.evidence = evidence }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text([evidence.title, evidence.received && evidence.state == "addressed" ? "Addressed" : nil,
                  evidence.outcome.map(label)].compactMap { $0 }.joined(separator: " · "))
            AgentTimestamp(value: evidence.recordedAt, prefix: "Recorded")
            if evidence.updatedAt != evidence.recordedAt { AgentTimestamp(value: evidence.updatedAt, prefix: "Updated") }
            AgentTimestamp(value: evidence.acknowledgedAt, prefix: "Acknowledged")
        }
        .checklistFont(.caption).foregroundStyle(.secondary)
    }
}
