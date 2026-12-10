import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct EpicProgressSummary: View {
    let id: WatchID
    let record: WatchValue
    let client: ChecklistClient
    let invalidation: UUID?

    @State private var progress: (done: Int64, total: Int)?
    @State private var loadedID: WatchID?
    @State private var error: String?

    package init(id: WatchID, record: WatchValue, client: ChecklistClient, invalidation: UUID? = nil) {
        self.id = id
        self.record = record
        self.client = client
        self.invalidation = invalidation
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            progressContent
        }
        .foregroundStyle(Color.checklistSecondaryText)
        .task(id: GroupDetailRefresh(id: id, revision: record["revision"].integer, invalidation: invalidation)) {
            await load()
        }
    }

    @ViewBuilder private var progressContent: some View {
        if let progress {
            if progress.total > 0 {
                ProgressView(value: Double(progress.done), total: Double(progress.total))
            }
            Text("\(progress.done) of \(progress.total) tickets done")
                .checklistFont(.caption)
        } else if let error {
            Text(error).checklistFont(.caption)
            Button("Retry Epic progress") { Task { await load() } }
        } else {
            ProgressView("Loading Epic progress")
        }
    }

    private func load() async {
        if loadedID != id { progress = nil }
        error = nil
        do {
            let current = try GroupRecord(kind: .epic, id: id, value: record)
            let total = try current.memberIDs().count
            let gateway = GroupGateway(client: client, project: id.project)
            let done = total == 0 ? 0 : try await gateway.doneCount(epic: id.id)
            try Task.checkCancellation()
            guard done <= total else { throw ClientError.stale }
            progress = (done, total)
            loadedID = id
        } catch is CancellationError {
        } catch {
            self.error = GroupOperationError.message(error)
        }
    }
}

private extension GroupGateway {
    func doneCount(epic: String) async throws -> Int64 {
        var query = WatchQuery(project: project, epic: epic)
        query.surface = .done
        let request = try query.request()
        let arguments = request.arguments.map { item in
            item.name == "limit" ? URLQueryItem(name: "limit", value: "1") : item
        }
        let result = try await read(.init(request.path, arguments: arguments, projectID: project))
        return try WatchTicketPage(result, project: project, excluding: []).matched
    }
}
