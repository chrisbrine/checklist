import ChecklistOwner
import ChecklistStyle
import ChecklistWatchCore
import SwiftUI

package struct WorkSubmissionEvidence: View {
    let manifest: WatchValue
    let ticket: WatchID
    let historical: Bool
    let open: (EvidenceTarget) -> Void

    package init(manifest: WatchValue, ticket: WatchID, historical: Bool, open: @escaping (EvidenceTarget) -> Void) {
        (self.manifest, self.ticket, self.historical, self.open) = (manifest, ticket, historical, open)
    }

    private var evidence: WatchValue { manifest["evidence"] }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            WorkRecordFacts(value: manifest, keys: [
                "digest", "acceptance_revision", "attempt_id", "author_principal", "author_session_id", "created_at",
            ])
            decision
            WorkPlaytestEvidence(bundle: evidence["playtest_bundle"], ticket: ticket, historical: historical, open: open)
            WorkRecordedChecks(rows: evidence["checks"].array)
            WorkEvidenceMeasures(rows: evidence["measures"].array)
        }
    }

    @ViewBuilder private var decision: some View {
        if let text = evidence["decision"].text("text") {
            DisclosureGroup("Recorded decision") {
                Text(text).checklistFont(.body).textSelection(.enabled)
                WorkRecordFacts(value: evidence["decision"], keys: ["actor", "origin", "sha256"])
            }
        }
    }
}

struct WorkArtifactReferences: View {
    let rows: [WatchValue]
    let ticket: WatchID
    let kind: Kind
    let open: (EvidenceTarget) -> Void

    var body: some View {
        ForEach(Array(rows.enumerated()), id: \.offset) { _, ref in
            if let target = kind.target(ref, ticket: ticket) {
                Button(target.name) { open(target) }.buttonStyle(.link).checklistFont(.body)
                WorkRecordFacts(value: ref, keys: ["sha256", "object_version", "recorded_at"])
            } else {
                WorkRecordFacts(value: ref, keys: ["name", "recorded_attachment_id", "attachment_id", "artifact_id",
                                                   "sha256", "recorded_at", "availability_label"])
            }
        }
    }

    enum Kind {
        case inspection
        case submission(Bool)
        case reviewReport(verifiedAttempt: Bool)

        func target(_ value: WatchValue, ticket: WatchID) -> EvidenceTarget? {
            switch self {
            case .inspection:
                return EvidenceTarget(value, ticket: ticket, reference: true, previous: true)
            case .submission(let historical):
                return EvidenceTarget(value, ticket: ticket, reference: true, previous: historical)
            case .reviewReport(let verifiedAttempt):
                guard verifiedAttempt, OwnerTicketContext.contains(value, on: ticket),
                      value.identifier("artifact_id") != nil, value["attachment_id"] == .null,
                      value["sha256"].string != nil, (value["attachment_revision"].integer ?? 0) > 0,
                      value["mode"].string == "managed", value["availability"].string == "available" else { return nil }
                return EvidenceTarget(value, ticket: ticket, reference: true, previous: true)
            }
        }
    }
}

private struct WorkPlaytestEvidence: View {
    let bundle: WatchValue
    let ticket: WatchID
    let historical: Bool
    let open: (EvidenceTarget) -> Void

    var body: some View {
        if !bundle.fields.isEmpty {
            DisclosureGroup("Playtest bundle") {
                WorkRecordFacts(value: bundle, keys: ["scenario"])
                WorkRecordFacts(value: bundle["build"], keys: ["build_id", "version", "platform"])
                files("Build", rows: [bundle["build"]])
                files("Saved state", rows: bundle["state_files"].array)
                files("Screenshots", rows: bundle["screenshots"].array)
                files("Log", rows: [bundle["log"]])
            }
        }
    }

    private func files(_ title: String, rows: [WatchValue]) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(title).checklistFont(.captionStrong)
            WorkArtifactReferences(rows: rows, ticket: ticket, kind: .submission(historical), open: open)
        }
    }
}

struct WorkRecordedChecks: View {
    let rows: [WatchValue]

    var body: some View {
        if !rows.isEmpty {
            DisclosureGroup("Recorded checks") {
                ForEach(Array(rows.enumerated()), id: \.offset) { _, check in
                    WorkRecordFacts(value: check, keys: ["name", "label", "result", "status", "detail", "notes", "reason"])
                }
            }
        }
    }
}

private struct WorkEvidenceMeasures: View {
    let rows: [WatchValue]

    var body: some View {
        if !rows.isEmpty {
            DisclosureGroup("Evidence measures") {
                ForEach(Array(rows.enumerated()), id: \.offset) { _, measure in
                    WorkRecordFacts(value: measure, keys: ["name", "unit", "before", "after", "limit"])
                }
            }
        }
    }
}
