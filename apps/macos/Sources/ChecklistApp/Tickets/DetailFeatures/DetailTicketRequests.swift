import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct DetailTicketRequests: View {
    let ticket: WatchID
    let record: WatchValue
    let client: ChecklistClient?
    let connected: Bool
    @State private var selected: DetailRequestReference?

    public init(ticket: WatchID, record: WatchValue, client: ChecklistClient?, connected: Bool) {
        self.ticket = ticket
        self.record = record
        self.client = client
        self.connected = connected
    }

    public var body: some View {
        Group {
            if let ref = DetailRequestReference(activeOn: record, ticket: ticket) {
                requestButton(ref)
            }
        }
        .sheet(item: $selected) { reference in
            if let client, connected { DetailRequestPreview(reference: reference, client: client) }
        }
        .onChange(of: connected) { _, live in if !live { selected = nil } }
    }

    private func requestButton(_ ref: DetailRequestReference) -> some View {
        section("Owner request") {
            Button("Open verification request", systemImage: "person.crop.circle.badge.questionmark") { selected = ref }
                .disabled(!connected || client == nil)
        }
    }
}

struct DetailRequestReference: Identifiable, Sendable {
    let id: OpaqueID
    let ticket: WatchID

    init?(activeOn record: WatchValue, ticket: WatchID) {
        guard record["id"].string.opaqueID == ticket.id.opaqueID,
              record["project_id"].string.opaqueID == ticket.project.opaqueID,
              let id = record["active_verification_request_id"].string, !id.isEmpty else { return nil }
        self.id = id.opaqueID
        self.ticket = ticket
    }

    init?(note: DetailHistoryRecord) {
        guard case .ticket(let ticket) = note.target, note.value["origin"].string == "human_ui",
              let request = note.value["human_request_id"].string, !request.isEmpty,
              note.value["human_response_id"].string?.isEmpty == false else { return nil }
        id = request.opaqueID
        self.ticket = ticket
    }

    func scoped(_ result: WatchValue) throws -> WatchValue {
        let request = result["request"].fields.isEmpty ? result : result["request"]
        guard request["id"].string.opaqueID == id,
              request["project_id"].string.opaqueID == ticket.project.opaqueID,
              request["task_id"].string.opaqueID == ticket.id.opaqueID else { throw WatchIssue.changed }
        return request
    }

    func read(using client: ChecklistClient) async throws -> WatchValue {
        let path = ["v1", "projects", ticket.project, "requests", id.rawValue]
        return try scoped(await client.ownerRead(path, project: ticket.project))
    }
}

struct DetailRequestPreview: View {
    let reference: DetailRequestReference
    let client: ChecklistClient
    var response: OpaqueID? = nil
    @Environment(\.dismiss) private var dismiss
    @State private var request: WatchValue?
    @State private var issue: WatchIssue?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Spacing.control) {
                if let request { form(request) }
                else if issue == nil { ProgressView("Loading request…") }
                if let issue { Text(issue.title).foregroundStyle(Color.checklistSecondaryText) }
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(Spacing.page)
        }
        .frame(minWidth: 430, minHeight: 280)
        .task { await refresh() }
    }

    @ViewBuilder private func form(_ request: WatchValue) -> some View {
        heading(request.text("title") ?? "Owner verification request")
        facts(request, fields: ["state", "status", "form_revision", "created_at", "requester_display", "answered_at"])
        if let brief = request.text("explanation", "description", "body") { DetailText(brief) }
        if !request["responses"].array.isEmpty || response != nil {
            DetailSavedResponses(request: request, ticket: reference.ticket, selected: response, client: client)
        }
        if request["state"].string == "pending" {
            Text("Open Needs You to respond.").foregroundStyle(Color.checklistSecondaryText)
        }
    }

    private func refresh() async {
        do {
            let loaded = try await reference.read(using: client)
            try Task.checkCancellation()
            request = loaded
        } catch is CancellationError { return }
        catch { issue = .init(error) }
    }
}
