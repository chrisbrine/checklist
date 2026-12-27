import ChecklistTransport
import ChecklistWatchCore
import Foundation

/// Only a project row can open Project Settings. Installation settings have no route here.
package struct WorkspaceSettingsTarget: Equatable, Sendable, Identifiable {
    let row: WatchRow
    package var id: WatchID { row.id }
    package var projectID: String { id.project }
    package var title: String { row.title }

    package func refreshed(using client: ChecklistClient) async throws -> Self {
        let scope = try await client.currentProjectScope(projectID)
        let catalog = try await client.ownerRead(["v1", "projects"], arguments: [
            URLQueryItem(name: "include_archived", value: "true")
        ])
        let projects = try catalog.requireArray("projects").compactMap { WatchRow($0, project: projectID) }
        guard let fresh = WorkspaceSettingsHandoff.resolve(projectID: projectID, visibleProjects: projects, connected: true)
        else { throw ClientError.revoked }
        guard try await client.currentProjectScope(projectID) == scope,
              try fresh.row.value.requiredRevision() == row.value["revision"].integer else { throw WatchIssue.changed }
        return fresh
    }
}

package enum WorkspaceSettingsHandoff {
    package static func resolve(
        projectID: String, visibleProjects: [WatchRow], connected: Bool
    ) -> WorkspaceSettingsTarget? {
        guard connected, !projectID.isEmpty else { return nil }
        let identity = WatchID(projectID, projectID)
        let matches = visibleProjects.filter { $0.id == identity }
        guard matches.count == 1, let row = matches.first else { return nil }
        return WorkspaceSettingsTarget(row: row)
    }

    package static func allowsRuleEdit(rule: AgentRule?, connected: Bool, hasClient: Bool) -> Bool {
        connected && hasClient && rule != nil
    }
}
