import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

struct WorkReviewSubmissionAccess {
    let read: WorkReviewRead
    let enabled: Bool
    let hooks: WorkReviewHooks
    let choose: (WorkReviewPrompt.Kind) -> Void
}

struct WorkReviewSubmissions: View {
    let snapshot: WorkReviewSnapshot
    let timeline: WorkReviewTimeline
    let policy: WatchValue?
    let access: WorkReviewSubmissionAccess
    @State private var selection: OpaqueID?

    private var current: OpaqueID? { snapshot.manifest.opaqueID }
    private var manifests: [OpaqueID] { timeline.manifests(current: snapshot.manifest, recorded: snapshot.recordedSubmissions) }
    private var selected: OpaqueID? { selection.flatMap { manifests.contains($0) ? $0 : nil } ?? manifests.first }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            WorkReviewRequirementsSummary(policy: policy, kind: snapshot.task["kind"].string, edit: access.hooks.openRequirements)
            section("Submissions and reviews") {
                if manifests.isEmpty {
                    Text("No submitted evidence is available on this ticket.").foregroundStyle(.secondary)
                } else {
                    manifestPicker
                    selectedSubmission
                }
            }
            WorkFindingsView(rows: unlinkedFindings, enabled: access.enabled, canWaive: snapshot.canWaive) {
                access.choose(.waiver($0))
            }
        }
    }

    private var unlinkedFindings: [WorkReviewRecord] {
        snapshot.rows("findings").filter {
            $0.identifier("manifest_id") == nil && $0.identifier("first_manifest_id") == nil
        }.compactMap(WorkReviewRecord.init)
    }

    private var manifestPicker: some View {
        Picker("Submission", selection: Binding(get: { selected }, set: { selection = $0 })) {
            ForEach(manifests, id: \.self) { id in
                Text(id == current ? "Current · " + id.rawValue : "Earlier · " + id.rawValue).tag(Optional(id))
            }
        }
    }

    @ViewBuilder private var selectedSubmission: some View {
        if let selected {
            WorkSelectedSubmission(snapshot: snapshot, timeline: timeline, manifestID: selected, access: access)
                .id(selected)
        }
    }
}

private struct WorkSelectedSubmission: View {
    let snapshot: WorkReviewSnapshot
    let timeline: WorkReviewTimeline
    let manifestID: OpaqueID
    let access: WorkReviewSubmissionAccess
    @State private var fetched: [WorkReviewRequest] = []
    @State private var packet: WatchValue?
    @State private var inlineIssue: String?
    @State private var loading = false
    @State private var preparing: WorkReviewRequest?
    @State private var loadID = UUID()

    private var current: Bool { manifestID == snapshot.manifest.opaqueID }
    private var revision: Int64? { snapshot.revision }

    private var manifest: WatchValue? {
        let available = snapshot.rows("manifests").first { $0["id"].string.opaqueID == manifestID }
        return available ?? packet?["target_manifest"]
    }

    private var candidateIDs: [OpaqueID] { timeline.reviewIDs(for: manifestID.rawValue) }
    private var loadKey: LoadKey { .init(revision: revision, ids: candidateIDs) }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            manifestPanel
            reviewRequests
            packetRequirements
            verdicts
            if let inlineIssue { Text(inlineIssue).foregroundStyle(.secondary).checklistFont(.caption) }
            if loading { ProgressView().controlSize(.small) }
        }
        .task(id: loadKey) { await load() }
        .sheet(item: $preparing) { WorkPrepareReview(read: access.read, request: $0) }
    }

    @ViewBuilder private var packetRequirements: some View {
        if let contract = packet?["review_contract"] {
            WorkReviewAppliedRequirements(
                title: contract["review_requirements_state"].string == "applied"
                    ? "Applied review requirements" : "Review requirements preview",
                snapshot: contract["review_requirements"]
            )
        }
    }

    @ViewBuilder private var manifestPanel: some View {
        if let manifest, !manifest.fields.isEmpty {
            WorkSubmissionEvidence(manifest: manifest, ticket: snapshot.ticket, historical: !current,
                                   open: access.hooks.openEvidence)
        } else {
            Text(current ? "The full submission is available through an open review gate."
                 : "This history identifies the earlier submission. Its immutable evidence requires a retained submission record.")
                .checklistFont(.caption).foregroundStyle(.secondary)
        }
        if let revision {
            let query = WorkSubmissionInspectionQuery(ticket: snapshot.ticket, revision: revision, manifest: manifestID)
            WorkSubmissionInspection(query: query, inline: inlineInspection,
                                     legacy: manifest?["evidence"]["artifact_refs"].array ?? [], historical: !current,
                                     client: access.read.client, open: access.hooks.openEvidence).id(query)
        }
        WorkFindingsView(rows: findings, enabled: access.enabled, canWaive: snapshot.canWaive) { access.choose(.waiver($0)) }
    }

    private var inlineInspection: [WatchValue]? {
        guard let rows = manifest?.fields["inspection_targets"] ?? packet?.fields["inspection_targets"],
              case .array(let targets) = rows,
              targets.allSatisfy({ OwnerTicketContext.contains($0, on: snapshot.ticket) }) else { return nil }
        return targets
    }

    private var findings: [WorkReviewRecord] {
        let values = snapshot.rows("findings") + (packet?["findings"].array ?? [])
        var seen = Set<OpaqueID>()
        return values.compactMap(WorkReviewRecord.init).filter {
            snapshot.acceptsScopedRecord($0.raw) && appliesToSelectedSubmission($0.raw) && seen.insert($0.id).inserted
        }
    }

    private func appliesToSelectedSubmission(_ finding: WatchValue) -> Bool {
        guard let target = finding.identifier("manifest_id") ?? finding.identifier("first_manifest_id") else { return false }
        return target.opaqueID == manifestID || (current && finding["state"].string == "open")
    }

    private var reviewRequests: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            ForEach(requests) { request in requestRow(request) }
            if current { missingGates }
        }
    }

    private var requests: [WorkReviewRequest] {
        let fromContext = snapshot.rows("review_requests").compactMap {
            WorkReviewRequest($0, ticket: snapshot.ticket, manifest: manifestID.rawValue)
        }
        var seen = Set<OpaqueID>()
        return (fetched + fromContext).filter { seen.insert($0.id).inserted }
    }

    private func requestRow(_ request: WorkReviewRequest) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            LabeledContent(request.label, value: request.state.workLabel).checklistFont(.captionStrong)
            WorkRecordFacts(value: request.raw, keys: ["reviewer_session_id", "supersedes_request_id", "reason"])
            WorkRecordFacts(value: request.raw["evidence_request"], keys: ["reason", "created_at"])
            requestButtons(request)
        }
        .checklistCard(padding: Spacing.small)
    }

    @ViewBuilder private func requestButtons(_ request: WorkReviewRequest) -> some View {
        if current && request.canPrepareInstruction {
            Button("Prepare independent review…") { preparing = request }
        }
        if current && request.canRetry {
            Button("Retry this gate…") { access.choose(.review(manifest: manifestID.rawValue, gate: request.gate, prior: request)) }
                .disabled(!access.enabled || snapshot.activeAttempt != nil)
        }
    }

    private var missingGates: some View {
        let gateNames = Set(requests.map(\.gate))
        let required = manifest?["required_gates"].array.compactMap(\.string) ?? []
        return ForEach(required.filter { !gateNames.contains($0) && $0 != "human_approval" }, id: \.self) { gate in
            Button("Request " + gate.workLabel + "…") {
                access.choose(.review(manifest: manifestID.rawValue, gate: gate, prior: nil))
            }.disabled(!access.enabled || snapshot.activeAttempt != nil)
        }
    }

    private var verdicts: some View {
        let supplied = snapshot.rows("reviews").compactMap(WorkReviewRecord.init).filter {
            $0.raw["manifest_id"].string.opaqueID == manifestID
        }
        return WorkVerdictRows(records: supplied, events: timeline.reviewEvents(for: manifestID.rawValue),
                               ticket: snapshot.ticket, open: access.hooks.openEvidence)
    }

    private func load() async {
        let currentRead = UUID()
        loadID = currentRead
        loading = true
        defer { if loadID == currentRead { loading = false } }
        fetched = []
        packet = nil
        inlineIssue = nil
        for id in candidateIDs {
            do {
                let request = try await access.read.review(id.rawValue, manifest: manifestID.rawValue)
                try Task.checkCancellation()
                guard loadID == currentRead else { return }
                fetched.append(request)
            } catch {
                if Task.isCancelled || loadID != currentRead { return }
                inlineIssue = workIssue(error)
            }
        }
        guard current, let request = requests.first(where: \.canPrepare) else { return }
        do {
            let reply = try await access.read.reviewContext(request)
            try Task.checkCancellation()
            guard loadID == currentRead else { return }
            packet = reply
        } catch { if !Task.isCancelled && loadID == currentRead { inlineIssue = workIssue(error) } }
    }

    private struct LoadKey: Hashable {
        let revision: Int64?
        let ids: [OpaqueID]
    }
}
