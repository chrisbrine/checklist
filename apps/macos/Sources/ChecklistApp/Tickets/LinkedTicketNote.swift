import ChecklistDetailFeatures
import ChecklistOwner
import ChecklistTransport
import SwiftUI
#if canImport(ChecklistPreferences)
import ChecklistPreferences
#endif

struct OwnerNoteLink: Hashable {
    let ticket: WatchID
    let message: String
    var delivery: DeliveryAlertAddress? = nil
    private let activation = UUID()
}

extension EnvironmentValues {
    @Entry var ownerNoteLink: OwnerNoteLink? = nil
}

struct LinkedTicketNote: View {
    let link: OwnerNoteLink
    let client: ChecklistClient
    let didChange: () -> Void
    @State private var page: DetailHistoryPage?
    @State private var cursor: String?
    @State private var seen: Set<String> = []
    @State private var issue: String?
    @State private var loadID = UUID()

    var body: some View {
        section("Linked note") {
            if let page {
                DetailHistory(page: page, subject: .ticket(link.ticket), client: client,
                              connected: true, didChange: didChange)
                if let delivery = link.delivery {
                    DetailDeliveryView(subject: .ticket(link.ticket), message: link.message.opaqueID, client: client,
                                       connected: true, exact: .init(id: delivery.delivery, generation: delivery.generation))
                }
            } else if let issue {
                Text(issue)
                earlierPages
            } else {
                ProgressView("Finding the linked note…")
            }
        }
        .task(id: loadID) { await load() }
    }

    @ViewBuilder private var earlierPages: some View {
        if cursor != nil { Button("Search earlier notes", action: searchEarlier) }
    }

    private func searchEarlier() {
        issue = nil
        loadID = UUID()
    }

    private func load() async {
        do {
            for _ in 0..<8 {
                let projection = try await read()
                let history = try projection.decode(WatchValue.self)
                try Task.checkCancellation()
                if let note = history["messages"].array.first(where: matches) {
                    page = .init(value: .object(["messages": .array([note])]), raw: projection.body)
                    return
                }
                guard let next = history["next_cursor"].string else {
                    cursor = nil
                    issue = "This note is unavailable."
                    return
                }
                guard seen.insert(next).inserted else { throw ClientError.invalidResponse }
                cursor = next
            }
            issue = "The note may be on an earlier page."
        } catch {
            if !Task.isCancelled { issue = "Couldn’t open the linked note." }
        }
    }

    private func read() async throws -> Projection {
        let id = link.ticket
        var args = [URLQueryItem(name: "task_id", value: id.id), .init(name: "limit", value: "40")]
        if let cursor { args.append(.init(name: "cursor", value: cursor)) }
        return try await client.read(.init(["v1", "projects", id.project, "history"], arguments: args,
                                           projectID: id.project, scopeGeneration: "linked-note:" + link.message, reusable: false))
    }

    private func matches(_ record: WatchValue) -> Bool {
        record["project_id"].string.opaqueID == link.ticket.project.opaqueID &&
            record["task_id"].string.opaqueID == link.ticket.id.opaqueID &&
            record["id"].string.opaqueID == link.message.opaqueID
    }
}
