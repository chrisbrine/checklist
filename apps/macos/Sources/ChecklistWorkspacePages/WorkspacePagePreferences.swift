import ChecklistSharedWeb
import Foundation
import Observation

/// Each workspace window keeps independent places for its four readers.
@MainActor @Observable
package final class WorkspacePagePreferences {
    package let agents: PagePreference
    package let activity: PagePreference
    package let overview: PagePreference
    package let projectInfo: PagePreference

    package init(window: UUID?, defaults: UserDefaults) {
        agents = PagePreference(window: window, defaults: defaults, page: WorkspacePageRegistry.agentsName)
        activity = PagePreference(window: window, defaults: defaults, page: WorkspacePageRegistry.activityName)
        overview = PagePreference(window: window, defaults: defaults, page: WorkspacePageRegistry.overviewName)
        projectInfo = PagePreference(window: window, defaults: defaults, page: WorkspacePageRegistry.projectInfoName)
    }

    /// Clear transient kept places across all four workspace pages (e.g. on revocation).
    package func leaveAll() {
        agents.leave()
        activity.leave()
        overview.leave()
        projectInfo.leave()
    }
}
