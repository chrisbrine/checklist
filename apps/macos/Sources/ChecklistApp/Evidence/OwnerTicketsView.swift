import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct OwnerTicketPage {
    package struct Ticket: Identifiable {
        package let id: WatchID
        package let key: String
        package let title: String
        let status: String?

        package init(_ row: WatchValue) throws {
            id = try WatchID(row.requiredText("project_id"), row.requiredText("id"))
            key = try row.requiredText("key")
            title = try row.requiredText("title")
            status = row["status_name"].string
        }
    }

    package let count: Int64
    package let rows: [Ticket]
    package let next: String?

    init(_ result: WatchValue) throws {
        let page = result["tickets_page"]
        guard result["schema_version"].integer == 1, let count = page["human_task_count"].integer, count >= 0,
              let more = page["has_more"].bool else { throw ClientError.invalidResponse }
        rows = try page.requireArray("tasks").map(Ticket.init)
        next = page["next_cursor"].string
        self.count = count
        guard more == (next?.isEmpty == false), Set(rows.map(\.id)).count == rows.count else {
            throw ClientError.invalidResponse
        }
    }

    package static func read(_ client: ChecklistClient, cursor: String?, limit: Int = 25, namespace: String? = nil) async throws -> Self {
        let arguments = [
            URLQueryItem(name: "filter", value: filter), .init(name: "limit", value: String(limit)),
            .init(name: "cursor", value: cursor),
        ].filter { $0.value != nil }
        return try await Self(client.ownerRead(["v1", "tickets"], arguments: arguments, namespace: namespace))
    }
    private static var filter: String {
        let json = #"{"view":{"group_by":"status","order_by":"manual","planned_assignee":"human","status_filter":"all","surface":"tickets","tag_filter":"all"}}"#
        return Data(json.utf8).base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }
}

package struct OwnerTicketsView: View {
    let client: ChecklistClient
    let visible: Set<OpaqueID>?
    let revoked: Set<OpaqueID>
    let namespace: String?
    let open: (WatchID) -> Void
    @State private var rows: [OwnerTicketPage.Ticket] = []
    @State private var count: Int64?
    @State private var cursor: String?
    @State private var next: String?
    @State private var issue: String?

    package init(client: ChecklistClient, visible: Set<OpaqueID>?, revoked: Set<OpaqueID>, namespace: String?, open: @escaping (WatchID) -> Void) {
        (self.client, self.visible, self.revoked, self.namespace, self.open) = (client, visible, revoked, namespace, open)
    }

    package var body: some View {
        OwnerTicketRows(count: count, rows: rows.filter(allows), open: open) {
            if let issue {
                OwnerIssueBanner(issue, retry: retry)
            } else if let next {
                Button("Load more") { cursor = next }
            }
        }
        .task(id: cursor) { await load(cursor) }
    }
    private func retry() { Task { await load(cursor) } }
    private func allows(_ row: OwnerTicketPage.Ticket) -> Bool {
        let project = row.id.project.opaqueID
        return !revoked.contains(project) && visible?.contains(project) != false
    }
    private func load(_ position: String?) async {
        do {
            let page = try await OwnerTicketPage.read(client, cursor: position, namespace: namespace)
            guard !Task.isCancelled, cursor == position else { return }
            var seen = Set<WatchID>()
            rows = ((position == nil ? [] : rows) + page.rows).filter { seen.insert($0.id).inserted }
            count = page.count
            next = page.next
            issue = nil
        } catch is CancellationError { return }
        catch ClientError.refused(_, "CURSOR_RESET") where position != nil && cursor == position && !Task.isCancelled {
            count = nil
            rows = []
            next = nil
            cursor = nil
        } catch {
            guard !Task.isCancelled, cursor == position else { return }
            issue = ownerIssue(error)
        }
    }
}

struct OwnerTicketRows<Footer: View>: View {
    let count: Int64?
    let rows: [OwnerTicketPage.Ticket]
    let open: (WatchID) -> Void
    @ViewBuilder let footer: () -> Footer
    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.small) {
                if let count {
                    heading(count == 0 ? "No tickets assigned to you" : "Assigned to you · \(count)")
                } else { ProgressView("Loading your tickets…") }
                ForEach(rows, content: row)
                footer()
            }
        }
    }
    private func row(_ ticket: OwnerTicketPage.Ticket) -> some View {
        Button { open(ticket.id) } label: {
            Label("\(ticket.key) · \(ticket.title)", systemImage: "ticket")
                .frame(maxWidth: .infinity, alignment: .leading)
                .checklistCard(padding: Spacing.control)
        }
        .buttonStyle(.plain).accessibilityHint(ticket.status ?? "")
    }
}

package func currentOwnerTicketCount(using client: ChecklistClient) async throws -> Int {
    try await Int(OwnerTicketPage.read(client, cursor: nil, limit: 1, namespace: "dock-badge").count)
}
