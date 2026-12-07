import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

struct WorkSubmissionInspectionQuery: Sendable, Hashable {
    let ticket: WatchID
    let revision: Int64
    let manifest: OpaqueID

    func read(using client: ChecklistClient, after previous: WorkSubmissionInspectionPage? = nil) async throws
        -> WorkSubmissionInspectionPage? {
        let scope = try await client.currentProjectScope(ticket.project)
        if let previous {
            guard previous.query == self, previous.scope == scope, previous.next != nil else { throw WatchIssue.changed }
        }
        let path = ["v1", "projects", ticket.project, "tickets", ticket.id, "context"]
        var args = [URLQueryItem(name: "detail_level", value: "full"),
                    .init(name: "expected_revision", value: String(revision)),
                    .init(name: "inspection_manifest_id", value: manifest.rawValue)]
        if let cursor = previous?.next { args.append(.init(name: "history_cursor", value: cursor)) }
        let result: WatchValue
        do { result = try await client.ownerRead(path, project: ticket.project, arguments: args) }
        catch let error as ClientError where error.isUnavailableProjection { return nil }
        guard try await client.currentProjectScope(ticket.project) == scope else { throw WatchIssue.changed }
        guard result.fields["inspection_targets"] != nil || result.fields["manifest_id"] != nil else {
            if previous != nil { throw WatchIssue.changed }
            return nil
        }
        return try WorkSubmissionInspectionPage(result, query: self, scope: scope, previous: previous)
    }
}

struct WorkSubmissionInspectionPage: Sendable {
    let query: WorkSubmissionInspectionQuery
    let scope: InstallationScope
    let rows: [WatchValue]
    let total: Int64
    let end: Int64
    let next: String?

    init(_ value: WatchValue, query: WorkSubmissionInspectionQuery, scope: InstallationScope,
         previous: WorkSubmissionInspectionPage?) throws {
        let task = value["task"]
        guard value["project_id"].string.opaqueID == query.ticket.project.opaqueID,
              task["id"].string.opaqueID == query.ticket.id.opaqueID,
              task["revision"].integer == query.revision,
              value["manifest_id"].string.opaqueID == query.manifest else { throw WatchIssue.changed }
        let rows = try value.requireArray("inspection_targets")
        let next = value["next_history_cursor"].string
        let offset = previous?.end ?? 0
        guard let total = value["inspection_total"].integer, total >= offset,
              previous?.total == nil || previous?.total == total,
              value["inspection_offset"].integer == offset,
              Int64(rows.count) == min(50, total - offset),
              rows.allSatisfy({ OwnerTicketContext.contains($0, on: query.ticket) }),
              Self.validCursor(value["next_history_cursor"], more: offset + Int64(rows.count) < total,
                               previous: previous?.next) else { throw WatchIssue.changed }
        self.query = query
        self.scope = scope
        self.rows = (previous?.rows ?? []) + rows
        self.total = total
        end = offset + Int64(rows.count)
        self.next = next
    }

    private static func validCursor(_ value: WatchValue, more: Bool, previous: String?) -> Bool {
        if !more { return value == .null }
        guard let cursor = value.string else { return false }
        return !cursor.isEmpty && cursor.opaqueID != previous.opaqueID
    }
}

struct WorkSubmissionInspection: View {
    let query: WorkSubmissionInspectionQuery
    let inline: [WatchValue]?
    let legacy: [WatchValue]
    let historical: Bool
    let client: ChecklistClient
    let open: (EvidenceTarget) -> Void
    @State private var page: WorkSubmissionInspectionPage?
    @State private var loading = false
    @State private var issue: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            artifactRows
            if inline == nil, page?.next != nil {
                Button("Show more recorded attachments", action: loadMore).disabled(loading)
            }
            if let issue { Text(issue).foregroundStyle(.secondary).checklistFont(.caption) }
            if loading { ProgressView().controlSize(.small) }
        }
        .task {
            if inline == nil { await load() }
        }
    }

    private func loadMore() { Task { await load(after: page) } }

    @ViewBuilder private var artifactRows: some View {
        if let rows = inline ?? page?.rows {
            WorkArtifactReferences(rows: rows, ticket: query.ticket, kind: .inspection, open: open)
        } else if !loading && issue == nil {
            WorkArtifactReferences(rows: legacy, ticket: query.ticket, kind: .submission(historical), open: open)
        }
    }

    private func load(after previous: WorkSubmissionInspectionPage? = nil) async {
        guard !loading else { return }
        loading = true
        issue = nil
        defer { loading = false }
        do {
            let loaded = try await query.read(using: client, after: previous)
            try Task.checkCancellation()
            page = loaded
        } catch is CancellationError { return }
        catch {
            page = nil
            issue = workIssue(error)
        }
    }
}
