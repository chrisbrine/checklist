import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

enum MediaClosureBlock: String, CaseIterable, Identifiable, Sendable {
    case pending, stale, missingFollowUp = "missing_follow_up"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .pending: "Pending decisions"
        case .stale: "Stale decisions"
        case .missingFollowUp: "Missing follow-up"
        }
    }
}

struct MediaClosureReference: Equatable, Sendable {
    let kind: MediaClosureBlock
    let item: String
    let target: String
    let decision: String?
    let basis: String

    init(_ value: WatchValue) throws {
        guard let kind = MediaClosureBlock(rawValue: try value.requiredText("kind")) else { throw ClientError.invalidResponse }
        self.kind = kind
        item = try value.requiredText("item_id")
        target = try value.requiredText("target_id")
        decision = value["decision_id"].string
        basis = try value.requiredText("review_basis_signature")
    }
}

package struct MediaRoundClosure: Equatable, Sendable {
    let project: String
    let round: String
    let scope: InstallationScope
    package let fields: [String: WatchValue]
    let counts: [MediaClosureBlock: Int64]
    let references: [MediaClosureReference]?
    let etag: String?
    package var isBlocked: Bool { counts.values.contains(where: { $0 > 0 }) }
    package static func read(_ round: String, using api: MediaClient) async throws -> Self? {
        let scope = try await api.client.currentProjectScope(api.project)
        guard let header = try await api.roundHeader(round), header.value["state"].string == "open" else { return nil }
        guard let counts = try await counts(header.value, round: round, using: api) else { return nil }
        guard try await api.client.currentProjectScope(api.project) == scope else { throw ClientError.stale }
        let references = try header.value["closure_readiness"] == .null ? nil :
            header.value.requireArray("closure_readiness_blockers").map(MediaClosureReference.init)
        return .init(project: api.project, round: round, scope: scope, fields: try MediaRoundFence(header: header.value).manifest(),
                     counts: counts, references: references, etag: header.etag)
    }

    func command(using api: MediaClient) throws -> MediaCommand {
        guard !isBlocked, api.project.opaqueID == project.opaqueID else { throw ClientError.stale }
        return .init(title: "Close round", method: "media_round_finish", subject: round, fields: fields) {
            guard try await api.client.currentProjectScope(project) == scope,
                  try await Self.read(round, using: api) == self else { throw ClientError.stale }
        }
    }

    private static func counts(_ header: WatchValue, round: String, using api: MediaClient) async throws -> [MediaClosureBlock: Int64]? {
        let authoritative = header["closure_readiness"]
        if authoritative != .null { return try parseCounts(authoritative, requireAll: true) }
        do {
            let fallback = try await api.query("media_item_counts", ["round_id": .string(round)])
            guard fallback["round_id"].string.opaqueID == round.opaqueID else { throw ClientError.stale }
            return try parseCounts(fallback["counts"], requireAll: false)
        } catch let error as ClientError where error.isUnavailableProjection {
            return nil
        }
    }

    private static func parseCounts(_ value: WatchValue, requireAll: Bool) throws -> [MediaClosureBlock: Int64] {
        guard case .object = value else { throw ClientError.invalidResponse }
        var counts: [MediaClosureBlock: Int64] = [:]
        for kind in MediaClosureBlock.allCases {
            let field = value[kind.rawValue]
            let count = !requireAll && field == .null ? 0 : field.integer
            guard let count, count >= 0 else { throw ClientError.invalidResponse }
            counts[kind] = count
        }
        return counts
    }
}

struct MediaRoundCloseView: View {
    let api: MediaClient
    let round: String
    let committed: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var readiness: MediaRoundClosure?
    @State private var issue: String?
    @State private var loading = true

    var body: some View {
        content.task { await load() }
    }

    @ViewBuilder private var content: some View {
        if let issue {
            MediaFeedbackSheet(title: "Close round", message: issue)
        } else if loading {
            ProgressView("Checking if the round can close…").padding(Spacing.page)
        } else if let readiness, readiness.isBlocked {
            MediaClosureBlockersView(readiness: readiness, dismiss: { dismiss() })
        } else if let command = try? readiness?.command(using: api) {
            MediaCommandDialog(api: api, command: command, unavailableMessage: "No closure available") { _ in committed() }
        } else {
            VStack(alignment: .leading, spacing: Spacing.group) {
                Text("No closure readiness available").foregroundStyle(.secondary)
                Button("Close", role: .cancel) { dismiss() }
            }.padding(Spacing.page)
        }
    }

    private func load() async {
        defer { if !Task.isCancelled { loading = false } }
        do {
            let current = try await MediaRoundClosure.read(round, using: api)
            try Task.checkCancellation()
            readiness = current
        } catch where !Task.isCancelled { issue = ownerIssue(error) }
        catch {}
    }
}

private struct MediaClosureBlockersView: View {
    let readiness: MediaRoundClosure
    let dismiss: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Close round").checklistFont(.title)
            summary
            if let references = readiness.references, !references.isEmpty {
                referenceList(references)
            }
            Button("Close", role: .cancel, action: dismiss)
        }.padding(Spacing.page).frame(width: 500)
    }

    private var summary: some View {
        ForEach(MediaClosureBlock.allCases) { kind in
            if let count = readiness.counts[kind], count > 0 {
                LabeledContent(kind.label, value: "\(count)")
            }
        }
    }

    private func referenceList(_ rows: [MediaClosureReference]) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.control) {
                ForEach(Array(rows.enumerated()), id: \.offset) { _, reference in details(reference) }
            }
        }.frame(maxHeight: 240)
    }

    private func details(_ row: MediaClosureReference) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(row.kind.label).checklistFont(.bodyStrong)
            LabeledContent("Item", value: row.item)
            LabeledContent("Target", value: row.target)
            if let decision = row.decision { LabeledContent("Decision", value: decision) }
            LabeledContent("Review basis", value: row.basis)
        }.checklistFont(.caption).textSelection(.enabled)
    }
}
