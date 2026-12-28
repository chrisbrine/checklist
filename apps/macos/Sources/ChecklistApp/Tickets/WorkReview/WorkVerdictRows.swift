import ChecklistOwner
import ChecklistStyle
import SwiftUI

package struct WorkVerdictRows: View {
    let records: [WorkReviewRecord]
    let events: [WorkReviewRecord]
    let ticket: WatchID
    let open: (EvidenceTarget) -> Void

    package init(records: [WorkReviewRecord], events: [WorkReviewRecord],
                 ticket: WatchID, open: @escaping (EvidenceTarget) -> Void) {
        (self.records, self.events, self.ticket, self.open) = (records, events, ticket, open)
    }

    package var body: some View {
        ForEach(records) { row in record(row.raw) }
        ForEach(unexpandedEvents) { event in
            DisclosureGroup(verdictTitle(event.raw)) {
                WorkRecordFacts(value: event.raw, keys: ["gate", "verdict", "actor", "occurred_at", "review_id"])
            }
        }
    }

    private var unexpandedEvents: [WorkReviewRecord] {
        let expanded = Set(records.map(\.id))
        return events.filter { event in
            guard let id = event.raw.identifier("review_id")?.opaqueID else { return true }
            return !expanded.contains(id)
        }
    }

    private func record(_ value: WatchValue) -> some View {
        DisclosureGroup(verdictTitle(value)) {
            WorkRecordFacts(value: value, keys: [
                "gate", "verdict", "actor_display", "actor", "reason", "check", "blocked_on", "final_report",
                "manifest_id", "review_request_id", "review_attempt_id", "created_at",
            ])
            WorkRecordedChecks(rows: value["checks"].array)
            WorkReviewAppliedRequirements(title: "Recorded review requirements",
                                          snapshot: value["review_requirement_snapshot"])
            WorkArtifactReferences(rows: value["evidence_refs"].array, ticket: ticket,
                                   kind: .reviewReport(verifiedAttempt: value.identifier("review_attempt_id") != nil), open: open)
            assessment(value["review_assessment"])
        }
    }

    private func verdictTitle(_ value: WatchValue) -> String {
        if let verdict = value["verdict"].string { return verdict.workLabel + " verdict" }
        return "Review verdict"
    }

    @ViewBuilder private func assessment(_ value: WatchValue) -> some View {
        let entries = value["items"].array + value["requirements"].array
        if !entries.isEmpty {
            ForEach(Array(entries.enumerated()), id: \.offset) { _, entry in
                WorkRecordFacts(value: entry, keys: ["requirement", "result", "rationale"])
            }
        }
    }
}
