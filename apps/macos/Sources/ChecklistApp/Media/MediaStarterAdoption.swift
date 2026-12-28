import ChecklistOwner
import ChecklistTransport
import Foundation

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
