import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct WorkSubmissionEvidence: View {
    let manifest: WatchValue
    let ticket: WatchID
    let historical: Bool
    let open: (EvidenceTarget) -> Void

    private var evidence: WatchValue { manifest["evidence"] }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            WorkRecordFacts(value: manifest, keys: [
                "digest", "acceptance_revision", "attempt_id", "author_principal", "author_session_id", "created_at",
            ])
            decision
            WorkArtifactReferences(rows: evidence["artifact_refs"].array, ticket: ticket, historical: historical, open: open)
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
    let historical: Bool
    let open: (EvidenceTarget) -> Void

    var body: some View {
        ForEach(Array(rows.enumerated()), id: \.offset) { _, ref in
            if let target = EvidenceTarget(ref, ticket: ticket, reference: true, previous: historical) {
                Button(target.name) { open(target) }.buttonStyle(.link).checklistFont(.body)
                WorkRecordFacts(value: target.metadata, keys: ["sha256", "object_version"])
            } else {
                WorkRecordFacts(value: ref, keys: ["name", "attachment_id", "artifact_id", "sha256"])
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
            WorkArtifactReferences(rows: rows, ticket: ticket, historical: historical, open: open)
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
