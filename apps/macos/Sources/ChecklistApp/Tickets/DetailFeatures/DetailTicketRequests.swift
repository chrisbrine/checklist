import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct DetailRequestReference: Identifiable, Sendable {
    let id: OpaqueID
    let ticket: WatchID

    init?(summary: WatchValue, ticket: WatchID) {
        guard summary["project_id"].string.opaqueID == ticket.project.opaqueID,
              summary["task_id"].string.opaqueID == ticket.id.opaqueID,
              let id = summary["id"].string, !id.isEmpty else { return nil }
        self.id = id.opaqueID
        self.ticket = ticket
    }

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

    func read(using client: ChecklistClient, namespace: String? = nil) async throws -> WatchValue {
        let path = ["v1", "projects", ticket.project, "requests", id.rawValue]
        return try scoped(await client.ownerRead(path, project: ticket.project, namespace: namespace))
    }
}

struct DetailRequestPreview: View {
    let reference: DetailRequestReference
    let client: ChecklistClient
    var response: OpaqueID? = nil
    @Environment(\.dismiss) private var dismiss
    @State private var request: WatchValue?
    @State private var issue: WatchIssue?
    @State private var unavailable = false
    @State private var reader = UUID()

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Spacing.control) {
                if let request { form(request) }
                else if unavailable { Text("No request is available.").foregroundStyle(.secondary) }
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
        if response == nil, request["state"].string == "pending" {
            Text("Open Needs You to respond.").foregroundStyle(Color.checklistSecondaryText)
        }
    }

    private func refresh() async {
        do {
            let loaded = try await reference.read(using: client, namespace: reader.uuidString)
            try Task.checkCancellation()
            request = loaded
        } catch is CancellationError { return }
        catch let error as ClientError where error.isUnavailableProjection { unavailable = true }
        catch { issue = .init(error) }
    }
}
