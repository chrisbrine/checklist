import ChecklistTransport
import ChecklistWatchCore
import Foundation

/// Validated native handoff target for Project Settings / Agent Rule confirmation.
/// Keeps all real rule mutations and confirmation dialogs strictly inside native `ChecklistWorkspaceSettings`.
package struct WorkspaceSettingsTarget: Equatable, Sendable {
    package let projectID: String
    package let title: String

    package init?(projectID: String, visibleProjects: [WatchRow]) {
        guard let row = visibleProjects.first(where: { $0.id.project.opaqueID == projectID.opaqueID }) else {
            return nil
        }
        self.projectID = row.id.project
        self.title = row.title
    }
}

/// Validates that a requested native settings handoff matches an active project in the window's live roster.
package enum WorkspaceSettingsHandoff {
    package static func resolve(
        projectID: String,
        visibleProjects: [WatchRow],
        connected: Bool
    ) -> WorkspaceSettingsTarget? {
        guard connected else { return nil }
        return WorkspaceSettingsTarget(projectID: projectID, visibleProjects: visibleProjects)
    }

    package static func allowsRuleEdit(rule: AgentRule?, connected: Bool, hasClient: Bool) -> Bool {
        connected && hasClient && rule != nil
    }
}
