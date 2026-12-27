import ChecklistOwner
import ChecklistTransport

package struct ProjectStorageSnapshot: Sendable {
    package let value: WatchValue
    let etag: String?
    package let scope: InstallationScope

    static func path(_ project: String) -> [String] { ["v1", "projects", project, "settings"] }

    package var canSaveArchive: Bool { etag != nil && ArchiveStoragePolicy.observed(value["archive_storage"]) != nil }

    func matches(_ other: Self) -> Bool {
        scope == other.scope && etag == other.etag && value["id"] == other.value["id"] &&
            value["revision"] == other.value["revision"] &&
            value["settings_revision"] == other.value["settings_revision"]
    }
}

extension StorageClient {
    package func projectSettings(_ project: String) async throws -> ProjectStorageSnapshot? {
        let scope = try await client.currentProjectScope(project)
        do {
            let response = try await projection(ProjectStorageSnapshot.path(project), project: project, reusable: true)
            let value = try response.decode(WatchValue.self)
            guard value["id"].string.opaqueID == project.opaqueID,
                  try await client.currentProjectScope(project) == scope else { throw ClientError.stale }
            _ = try value.requiredRevision()
            return .init(value: value, etag: response.etag, scope: scope)
        } catch let error as ClientError where error.isUnavailableProjection {
            return nil
        }
    }
}

package func storagePolicyIntent(_ method: String, project: String, field: String,
                         value: WatchValue, observed: ProjectStorageSnapshot) throws -> StorageIntent {
    let snapshot = observed.value
    guard snapshot["id"].string.opaqueID == project.opaqueID,
          let revision = snapshot["revision"].integer, revision > 0 else { throw ClientError.stale }
    var fields: [String: WatchValue] = ["expected_revision": .integer(revision), field: value]
    if method == "archive_storage_settings" {
        guard observed.canSaveArchive, let settingsRevision = snapshot["settings_revision"].integer,
              settingsRevision > 0 else { throw ClientError.stale }
        fields["settings_revision"] = .integer(settingsRevision)
    }
    return try StorageIntent(method, project: project, key: field, fields: fields,
                             check: .init(path: ProjectStorageSnapshot.path(project), field: ["revision"],
                                          value: .integer(revision), projectSettings: observed))
}
