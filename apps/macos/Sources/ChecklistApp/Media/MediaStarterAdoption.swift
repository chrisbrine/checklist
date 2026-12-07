import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaNavigation {
    let projection: MediaProjection
    let types: [MediaRow]

    init(_ response: Projection, project: String) throws {
        let value = try response.decode(WatchValue.self)
        types = try value.requireArray("types").map { try MediaRow($0) }
        guard Set(types.map { $0.id.opaqueID }).count == types.count,
              types.allSatisfy({ $0.record["project_id"].string.opaqueID == project.opaqueID }) else {
            throw ClientError.invalidResponse
        }
        projection = .init(value: value, etag: response.etag)
    }
}

extension MediaClient {
    func navigation() async throws -> MediaNavigation? {
        do {
            return try await MediaNavigation(projection("media_navigation", reusable: true), project: project)
        } catch let error as ClientError where error.isUnavailableProjection {
            return nil
        }
    }
}

struct MediaStarterObservation: Sendable {
    let project: String
    let scope: InstallationScope
    let revision: Int64
    let etag: String?

    static func read(using api: MediaClient) async throws -> Self? {
        let scope = try await api.client.currentProjectScope(api.project)
        guard let navigation = try await api.navigation() else { return nil }
        guard try await api.client.currentProjectScope(api.project) == scope else { throw ClientError.stale }
        let revision = try navigation.projection.value.requiredRevision()
        return .init(project: api.project, scope: scope, revision: revision, etag: navigation.projection.etag)
    }

    func command(_ starter: MediaStarter, title: String, using api: MediaClient) -> MediaCommand {
        var fields: [String: WatchValue] = ["starter": .string(starter.wireID), "expected_revision": .integer(revision)]
        if !title.isEmpty { fields["title"] = .string(title) }
        return .init(title: "Enable starter", method: "media_type_adopt_starter", subject: starter.wireID, fields: fields) {
            guard api.project.opaqueID == project.opaqueID,
                  try await api.client.currentProjectScope(project) == scope,
                  let current = try await Self.read(using: api), current.revision == revision,
                  current.etag == etag, current.scope == scope else { throw ClientError.stale }
        }
    }
}

struct MediaStarterAdoptionSheet: View {
    let api: MediaClient
    let starter: MediaStarter
    let committed: (String) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var observation: MediaStarterObservation?
    @State private var loading = true
    @State private var title = ""
    @State private var issue: String?
    @State private var status = MediaCommandState()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text(starter.rawValue).checklistFont(.title)
            if loading { ProgressView("Checking review types…") }
            else if let issue { MediaError(message: issue) }
            else if let observation, !status.unavailable { controls(observation) }
            else { Text("No starter available").foregroundStyle(.secondary) }
            Button("Close", role: .cancel) { dismiss() }.disabled(status.running || status.hasPending)
        }
        .padding(Spacing.page).frame(width: 465)
        .task { await load() }
        .interactiveDismissDisabled(status.running || status.hasPending)
    }

    private func controls(_ observation: MediaStarterObservation) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            TextField("Review type name", text: $title, prompt: Text(starter.rawValue))
                .disabled(status.running || status.hasPending)
            MediaCommandFeedback(status: status) { retry in
                Task { complete(await status.recover(using: api, retry: retry)) }
            }
            Button("Enable starter") {
                let command = observation.command(starter, title: title.trimmingCharacters(in: .whitespacesAndNewlines), using: api)
                Task { complete(await status.send(command, using: api)) }
            }
            .buttonStyle(.borderedProminent).disabled(status.running || status.hasPending)
        }
    }

    private func load() async {
        defer { if !Task.isCancelled { loading = false } }
        do {
            let current = try await MediaStarterObservation.read(using: api)
            try Task.checkCancellation()
            observation = current
        } catch where !Task.isCancelled { issue = ownerIssue(error) }
        catch {}
    }

    private func complete(_ result: WatchValue?) {
        guard let result else { return }
        guard result["project_id"].string.opaqueID == api.project.opaqueID, let id = result["id"].string else {
            issue = "The server returned an unexpected review type."
            return
        }
        committed(id)
    }
}
